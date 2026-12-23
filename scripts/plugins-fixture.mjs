// A small copy of this repository for the tests that compare what plugins are built from: the real
// workflows and scripts, and stand-ins for the crates. Test support only.
import { execFileSync } from 'node:child_process';
import { appendFileSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CATALOG_FILES, idsOfKind } from './plugins-catalog.mjs';

const ROOT = fileURLToPath(new URL('..', import.meta.url));

/** Every plugin id with its crate. */
export const CRATES = Object.fromEntries(Object.keys(CATALOG_FILES)
  .flatMap((kind) => idsOfKind(kind).map((id) => [id, `mochi-${kind}-${id}`])));

/** Who depends on whom, in place of Cargo.lock. `name@version` is a crate from crates.io. */
const GRAPH = {
  ...Object.fromEntries(Object.values(CRATES).map((crate) => [crate, {
    deps: ['mochi-plugin-sdk', 'serde_json@1.0.0'], dev: ['axum@0.8.0', 'mochi-store'],
  }])),
  'mochi-plugin-sdk': { deps: ['tokio@1.0.0'], dev: [] },
  'mochi-store': { deps: ['rusqlite@0.30.0'], dev: [] },
  'mochi-server': { deps: ['axum@0.8.0', 'mochi-store', 'mochi-plugin-sdk'], dev: [] },
};

/** `cargo metadata` of the fixture in `dir`, from its graph.json. */
export function fixtureMetadata(dir) {
  const graph = JSON.parse(readFileSync(join(dir, 'graph.json'), 'utf8'));
  const idOf = (name) => (name.includes('@') ? `registry+https://example.com#${name}` : `path+file:///${name}`);
  const third = new Set(Object.values(graph).flatMap(({ deps, dev }) => [...deps, ...dev]).filter((name) => name.includes('@')));
  return {
    workspace_root: dir,
    packages: [
      ...Object.entries(graph).map(([name, { build }]) => ({
        id: idOf(name), name, version: '0.3.0', source: null, manifest_path: join(dir, 'crates', name, 'Cargo.toml'),
        targets: [{ kind: ['lib'] }, ...(build ? [{ kind: ['custom-build'] }] : [])],
      })),
      ...[...third].map((name) => ({
        id: idOf(name), name: name.split('@')[0], version: name.split('@')[1], source: 'registry+https://example.com',
        manifest_path: join('/registry', name, 'Cargo.toml'), targets: [{ kind: ['lib'] }, { kind: ['custom-build'] }],
      })),
    ],
    resolve: {
      nodes: [
        ...Object.entries(graph).map(([name, { deps, dev }]) => ({
          id: idOf(name),
          deps: [
            ...deps.map((dep) => ({ pkg: idOf(dep), dep_kinds: [{ kind: null, target: null }] })),
            ...dev.map((dep) => ({ pkg: idOf(dep), dep_kinds: [{ kind: 'dev', target: null }] })),
          ],
        })),
        ...[...third].map((name) => ({ id: idOf(name), deps: [] })),
      ],
    },
  };
}

const REAL_FILES = ['.github/workflows/build.yml', '.github/workflows/dev-update.yml', 'rust-toolchain.toml', 'Cargo.toml',
  // The script that packs the plugins, and what it imports.
  ...['plugin-package', 'check-version', 'cli-paths', 'is-main', 'minisign'].map((name) => `scripts/${name}.mjs`)];

/**
 * A git repository like this one, on the branch `dev`. `commit` changes files (null removes one)
 * and returns the new commit; `branch(name)` gives the same function for a branch of its own.
 */
export function pluginRepo(t) {
  const dir = mkdtempSync(join(tmpdir(), 'plugin-repo-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  // git is a developer tool found on PATH by design.
  const git = (args, input) => execFileSync('git', ['-C', dir, ...args], { encoding: 'utf8', input }).trim(); // NOSONAR
  git(['init', '--quiet', '--initial-branch=dev']);
  // As GitHub does, serve any commit that is asked for by its SHA.
  appendFileSync(join(dir, '.git', 'config'), '[uploadpack]\nallowAnySHA1InWant = true\n');
  const branch = (name) => {
    const tree = new Map();
    const data = (text) => `data ${Buffer.byteLength(text)}\n${text}\n`;
    // fast-import needs no files on disk and one process a commit, which Windows runs far sooner.
    const commit = (files) => {
      const parent = tree.size ? `from refs/heads/${name}^0\n` : '';
      for (const [path, text] of Object.entries(files)) {
        if (text === null) tree.delete(path);
        else tree.set(path, text);
      }
      git(['fast-import', '--quiet', '--done'], [
        `commit refs/heads/${name}\ncommitter Test <test@example.com> 1 +0000\n${data('change')}${parent}deleteall\n`,
        ...[...tree].map(([path, text]) => `M 100644 inline ${path}\n${data(text)}`), 'done\n',
      ].join(''));
      return git(['rev-parse', `refs/heads/${name}`]);
    };
    return { commit, read: (path) => tree.get(path) };
  };
  const { commit, read } = branch('dev');
  const first = commit({
    ...Object.fromEntries(REAL_FILES.map((path) => [path, readFileSync(join(ROOT, path), 'utf8').replaceAll('\r\n', '\n')])),
    'graph.json': JSON.stringify(GRAPH),
    'README.md': 'MochiPrep',
    'scripts/plugins-catalog.mjs': '// writes the catalogs',
    ...Object.fromEntries(Object.keys(GRAPH).flatMap((crate) => [
      [`crates/${crate}/Cargo.toml`, `[package]\nname = "${crate}"\n`],
      [`crates/${crate}/src/lib.rs`, `//! ${crate}\n`],
      [`crates/${crate}/tests/all.rs`, `// ${crate}\n`],
    ])),
    ...Object.fromEntries(Object.values(CRATES).map((crate) => [`crates/${crate}/manifest.json`, `{"id":"${crate}"}\n`])),
  });
  return { dir, git, read, commit, branch, first, graph: structuredClone(GRAPH) };
}
