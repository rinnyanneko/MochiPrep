// What each official plugin is built from at a commit, so the Dev channel can tell a plugin that
// changed from one that was only built again (scripts/dev-catalogs.mjs). The executables cannot
// tell: MOCHIPREP_BUILD_VERSION is compiled into them, so every build's bytes differ.
//
// Too many inputs cost the owner a needless update; a missing one would leave them on old code.
// So whatever this cannot follow is an error, which the caller takes as changed. The compiler is
// not here, since no file names its exact version: dev-catalogs.mjs reads it from the packages.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { CATALOG_FILES, idsOfKind } from './plugins-catalog.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';

const BUILD_WORKFLOW = '.github/workflows/build.yml';
const DEV_WORKFLOW = '.github/workflows/dev-update.yml';
/** Files every plugin is built with. */
const SHARED = /^(Cargo\.toml|rust-toolchain(\.toml)?|\.cargo\/.*|\.github\/actions\/.*)$/;
/** Cargo compiles these folders of a crate for its own tests and examples only. */
const NOT_BUILT = /^(tests|examples|benches)\//;

/** Every official plugin's crate, by plugin id. One cargo command in build.yml builds them all. */
const CRATES = Object.fromEntries(Object.keys(CATALOG_FILES)
  .flatMap((kind) => idsOfKind(kind).map((id) => [id, `mochi-${kind}-${id}`])));

/** The workspace in `dir` as cargo resolves it for the shipped targets. Runs none of its code. */
function cargoMetadata(dir) {
  const targets = KNOWN_TRIPLES.flatMap((triple) => ['--filter-platform', triple]);
  // The toolchain that rustup put on PATH, as for the build itself.
  return JSON.parse(execFileSync('cargo', ['metadata', '--locked', '--format-version', '1', ...targets], { // NOSONAR
    cwd: dir, encoding: 'utf8', maxBuffer: 1 << 28, stdio: ['ignore', 'pipe', 'inherit'],
  }));
}

/** The packages compiled into `crate`: its dependencies and theirs, but no dev-dependencies. */
function closure({ packages, resolve }, crate) {
  const root = packages.find(({ name, source }) => name === crate && source === null);
  if (!root) throw new Error(`there is no crate ${crate}`);
  const nodes = new Map(resolve.nodes.map((node) => [node.id, node]));
  const found = new Set();
  const queue = [root.id];
  while (queue.length) {
    const id = queue.pop();
    if (found.has(id)) continue;
    found.add(id);
    // The graph holds every feature the workspace turns on, so it can name a dependency too many,
    // never one too few.
    queue.push(...nodes.get(id).deps.filter(({ dep_kinds }) => dep_kinds.some(({ kind }) => kind !== 'dev')).map(({ pkg }) => pkg));
  }
  return packages.filter(({ id }) => found.has(id));
}

/** The folder of a crate of the workspace. */
const folderOf = ({ workspace_root: root }, { manifest_path: manifest }) => path.relative(root, path.dirname(manifest)).split(path.sep).join('/');

/** As `folderOf`, for a crate whose files are all that it is built from. */
function sourceFolder(metadata, pkg) {
  const { name, targets } = pkg;
  const folder = folderOf(metadata, pkg);
  if (!folder || folder.startsWith('..') || path.isAbsolute(folder)) throw new Error(`${name} has no folder of its own in the repository`);
  if (targets.some(({ kind }) => kind.includes('custom-build') || kind.includes('proc-macro'))) {
    throw new Error(`${name} runs code while it is built, which can read anything`);
  }
  return folder;
}

/** The part of build.yml that can change a plugin: everything up to the upload of the signed ones. */
function packagingSteps(text) {
  const upload = text.indexOf('name: signed-plugin-');
  if (upload === -1) throw new Error(`${BUILD_WORKFLOW} has no upload of the signed plugins`);
  const next = text.indexOf('\n      - ', upload);
  return next === -1 ? text : text.slice(0, next);
}

/** The job of dev-update.yml that calls build.yml. The other jobs only check and publish. */
function buildJob(text) {
  const job = /^ {2}build:\n(?:(?: {3}.*)?\n)*/m.exec(text)?.[0];
  if (!job) throw new Error(`${DEV_WORKFLOW} has no build job`);
  return job;
}

const hash = (text) => createHash('sha256').update(text).digest('hex');

/** The files of the repository that the Rust source `text` of `file` compiles in. */
function included(file, text) {
  const macros = text.matchAll(/\binclude(?:_str|_bytes)?!\s*[([{]\s*(?:"([^"\\]*)")?/g);
  const modules = text.matchAll(/\bpath\s*=\s*"([^"\\]*\.rs)"/g);
  // A name that is not plain text is one no file is found under.
  return [...macros, ...modules].map(([, name]) => name && path.posix.join(path.posix.dirname(file), name));
}

/** Refuses a compile-time variable in `text` whose value no file of the repository says. */
function checkVariables(file, text) {
  for (const [, name = '(unnamed)'] of text.matchAll(/\b(?:option_)?env!\s*[([{]\s*(?:"([^"]*)")?/g)) {
    // The version is the one difference between builds that is not a change.
    if (name !== 'MOCHIPREP_BUILD_VERSION' && !name.startsWith('CARGO_')) {
      throw new Error(`${file} compiles in the variable ${name}`);
    }
  }
}

/** Adds `own`, the files of a plugin's crates, and every file they compile in to `inputs`. */
function addSources(inputs, own, { files, read }) {
  const queue = [...own];
  while (queue.length) {
    const file = queue.pop();
    if (inputs.has(file)) continue;
    inputs.set(file, files.get(file));
    if (!file.endsWith('.rs')) continue;
    const text = read(file);
    checkVariables(file, text);
    for (const name of included(file, text)) {
      if (!files.has(name)) throw new Error(`${file} compiles in a file this check cannot find`);
      // It may have modules in files of their own, which only the compiler's rules would find.
      if (name.endsWith('.rs') && !own.has(name)) throw new Error(`${file} compiles in Rust source from outside its crates`);
      queue.push(name);
    }
  }
}

/** The packaging scripts the steps in `text` run, with every script those import. */
function scriptsOf(text, { files, read }) {
  const scripts = new Set();
  const queue = [...text.matchAll(/\bscripts\/[\w.-]+\.\w+/g)].map(([name]) => name);
  while (queue.length) {
    const file = queue.pop();
    if (scripts.has(file) || !files.has(file)) continue;
    scripts.add(file);
    queue.push(...[...read(file).matchAll(/\b(?:from|import)[\s(]*['"]\.\/([\w.-]+)['"]/g)].map(([, name]) => `scripts/${name}`));
  }
  return scripts;
}

/** What every plugin shares, by name: the same names and values mean the same build. */
function sharedInputs(tree, metadata) {
  const { files, read } = tree;
  const inputs = new Map([...files].filter(([file]) => SHARED.test(file)));
  const steps = packagingSteps(read(BUILD_WORKFLOW));
  inputs.set(BUILD_WORKFLOW, hash(steps));
  inputs.set(DEV_WORKFLOW, hash(buildJob(read(DEV_WORKFLOW))));
  for (const file of scriptsOf(steps, tree)) inputs.set(file, files.get(file));
  // One cargo command builds the plugins, so a feature that one of them turns on in a dependency is
  // on for all. The features follow from these manifests and the locked versions.
  for (const pkg of new Set(Object.values(CRATES).flatMap((crate) => closure(metadata, crate)))) {
    if (pkg.source === null) {
      const manifest = `${folderOf(metadata, pkg)}/Cargo.toml`;
      inputs.set(manifest, files.get(manifest));
    } else {
      inputs.set(`Cargo.lock: ${pkg.name} ${pkg.version}`, pkg.source);
    }
  }
  return inputs;
}

/** The files of `commit` in `repo`, and its text and metadata, while `use` runs. */
function withTree(repo, commit, metadataOf, use) {
  // git is the runner's own, found on PATH by design.
  const git = (args, options) => execFileSync('git', ['-C', repo, ...args], { encoding: 'utf8', maxBuffer: 1 << 28, stdio: 'pipe', ...options }); // NOSONAR
  // "<mode> <type> <hash>\t<path>", so a file's value changes with its content.
  const files = new Map(git(['ls-tree', '-r', '-z', '--full-tree', commit]).split('\0').filter(Boolean)
    .map((line) => line.split('\t')).map(([about, file]) => [file, about]));
  // The real path: cargo names its folders by it.
  const temp = realpathSync(mkdtempSync(path.join(tmpdir(), 'plugin-inputs-')));
  try {
    // An index of its own, so the checkout this runs in stays as it is.
    const env = { ...process.env, GIT_INDEX_FILE: path.join(temp, 'index') };
    const dir = path.join(temp, 'tree');
    git(['read-tree', commit], { env });
    git(['checkout-index', '--all', `--prefix=${dir.split(path.sep).join('/')}/`], { env });
    const read = (file) => readFileSync(path.join(dir, file), 'utf8').replaceAll('\r\n', '\n');
    return use({ files, read }, metadataOf(dir));
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}

/**
 * Every plugin's inputs at `commit` of `repo`, by plugin id: a map from each input's name to its
 * value, or the Error that says why they cannot be known. Throws when that is so for all of them.
 */
export function pluginInputs(repo, commit, metadataOf = cargoMetadata) {
  return withTree(repo, commit, metadataOf, (tree, metadata) => {
    const shared = sharedInputs(tree, metadata);
    return Object.fromEntries(Object.entries(CRATES).map(([id, crate]) => {
      try {
        const folders = closure(metadata, crate).filter(({ source }) => source === null).map((pkg) => sourceFolder(metadata, pkg));
        const inputs = new Map(shared);
        const own = folders.flatMap((folder) => [...tree.files.keys()]
          .filter((file) => file.startsWith(`${folder}/`) && !NOT_BUILT.test(file.slice(folder.length + 1))));
        addSources(inputs, new Set(own), tree);
        return [id, inputs];
      } catch (error) {
        return [id, error];
      }
    }));
  });
}

/** The names of the inputs that differ between two commits' `pluginInputs` of one plugin. */
export function changedInputs(before, after) {
  return [...new Set([...before.keys(), ...after.keys()])].filter((name) => before.get(name) !== after.get(name))
    .sort((a, b) => a.localeCompare(b));
}
