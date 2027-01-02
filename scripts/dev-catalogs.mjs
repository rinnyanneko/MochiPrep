// Writes the Dev channel's plugin catalogs for one build. A plugin that changed is listed as this
// build made it. One that did not keeps its published entry, so the app offers no update for it:
// updating an exchange plugin disconnects and disarms the owner's accounts.
//
//   node scripts/dev-catalogs.mjs <version> <commit> <attempt> <package base URL> <packages dir>
//
// The folder holds every package of this build, signed by the Dev key in
// $MOCHIPREP_DEV_UPDATER_PUBKEY, and gets both catalogs. A kept plugin's published packages take
// the place of the new ones there, so the publisher finds exactly what the catalogs list.
//
// A plugin is only kept when everything about its published entry checks out. Whatever is missing,
// unknown or not signed means the new build of it is published. The exception is a published package
// that is there but cannot be downloaded: that says nothing about the plugin, so the build stops.
import { execFile, execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { isDeepStrictEqual, promisify } from 'node:util';
import { oneLine } from './cli-paths.mjs';
import { buildFolder, mayKeep, pluginBuild, verifiedCatalog } from './dev-update.mjs';
import { isMain } from './is-main.mjs';
import { changedInputs, pluginInputs } from './plugin-inputs.mjs';
import { devKeyText } from './plugin-package.mjs';
import { CATALOG_FILES, buildCatalog, catalogEntry, packageAssetName, readPackages } from './plugins-catalog.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';

/** The app takes no larger package either (`UPLOAD_LIMIT`). */
const PACKAGE_LIMIT = 64 * 1024 * 1024;

/** Seconds before each further attempt at a download that failed. publish-forgejo-update.sh waits as long. */
const RETRY_WAITS = [10, 30, 60];

/** A published package that may well be there, but that the host did not hand over. */
class DownloadFailed extends Error {}

/**
 * One request for `url`: the HTTP status, or 0 without a whole answer, the body, and what to say of a
 * failure. The host is behind Cloudflare, whose event log finds a refusal by its ray.
 */
async function request(url) {
  try {
    const { stdout, stderr } = await promisify(execFile)('curl', ['--proto', '=https', '--proto-redir', '=https', '--location',
      '--silent', '--show-error', '--max-time', '300', '--write-out', '%{stderr}%{http_code} %header{cf-ray}', url],
    { encoding: 'buffer', maxBuffer: PACKAGE_LIMIT });
    const [status, ray] = stderr.toString().trim().split(' ');
    return { status: Number(status), body: stdout, detail: `HTTP ${status}${ray ? `, Cloudflare ray ${ray}` : ''}` };
  } catch (error) {
    // Not the error's own message, which is the whole command.
    return { status: 0, detail: error.stderr?.toString().split('\n')[0].trim() || error.code };
  }
}

/** The package at `url`. Throws `DownloadFailed` unless the host says that there is none. */
export async function fetchPackage(url, { get = request, wait = sleep } = {}) {
  const name = url.split('/').at(-1);
  for (const seconds of [...RETRY_WAITS, null]) {
    const { status, body, detail } = await get(url);
    if (status === 200) return body;
    if (status === 404 || status === 410) throw new Error(`the published ${name} is gone (HTTP ${status})`);
    if (seconds === null) throw new DownloadFailed(`the published ${name} could not be downloaded (${detail})`);
    await wait(seconds * 1000);
  }
}

// git is the runner's own, found on PATH by design, as in the workflow's shell steps.
const git = (repo, ...args) => execFileSync('git', ['-C', repo, ...args], { encoding: 'utf8', stdio: 'pipe' }); // NOSONAR

/** Reads a Dev file of the feed as it is on GitHub now, not as a cache of its raw files has it. */
function openFeed(repo) {
  try {
    git(repo, 'fetch', '--quiet', 'origin', 'refs/heads/update-feed');
    const commit = git(repo, 'rev-parse', 'FETCH_HEAD').trim();
    return (file) => git(repo, 'show', `${commit}:dev/${file}`);
  } catch {
    return () => {
      throw new Error('there is no published Dev feed to compare with');
    };
  }
}

/** Every plugin's inputs at a commit, worked out once for each. CI's checkout has only its own. */
function inputsReader(repo, readInputs) {
  const known = new Map();
  const read = (commit) => {
    try {
      git(repo, 'cat-file', '-e', `${commit}^{commit}`);
    } catch {
      git(repo, 'fetch', '--quiet', '--depth=1', 'origin', commit);
    }
    return readInputs(repo, commit);
  };
  return (commit, id) => {
    if (!known.has(commit)) {
      try {
        known.set(commit, read(commit));
      } catch (error) {
        known.set(commit, error);
      }
    }
    const inputs = known.get(commit) instanceof Error ? known.get(commit) : known.get(commit)[id];
    if (inputs instanceof Error) throw inputs;
    return inputs;
  };
}

/**
 * The commit of the compiler that built a package, from the paths of the standard library in its
 * executable. build.yml names a Rust version without its patch release, so no file says it.
 */
function compilerOf(bytes) {
  const executable = Buffer.from(JSON.parse(bytes).executable, 'base64').toString('latin1');
  const found = new Set([...executable.matchAll(/\/rustc\/([0-9a-f]{40})[/\\]/g)].map(([, commit]) => commit));
  if (found.size !== 1) throw new Error('its packages do not say which compiler built them');
  return [...found][0];
}

/** The names in `changed`, short enough for one line of a log. */
function named(changed) {
  const more = changed.length > 3 ? ` and ${changed.length - 3} more` : '';
  return `${changed.slice(0, 3).join(', ')}${more} changed`;
}

/** Finds a plugin's published entry in the catalog `file`. Throws when there is none to trust. */
function publishedEntries(file, feed, officialKey) {
  try {
    const { plugins } = verifiedCatalog(file, feed(file), feed(`${file}.minisig`), officialKey);
    return (id) => {
      const entry = plugins.find((published) => published.id === id);
      if (!entry) throw new Error('the published catalog does not list it');
      return entry;
    };
  } catch (error) {
    return () => {
      throw error;
    };
  }
}

/** Throws unless a build at `version` could list `entry` in place of `plugin`, its own. */
function checkComparable(entry, plugin, version) {
  if (!mayKeep(version, entry.version)) throw new Error(`${entry.version} is not an earlier build for the same Stable`);
  if (entry.protocol_version !== plugin.protocol_version) throw new Error('the published one speaks another protocol version');
  if (!isDeepStrictEqual(new Set(Object.keys(entry.targets)), new Set(KNOWN_TRIPLES))) throw new Error('the published one is for other targets');
}

/**
 * The published packages of `entry`, in `folder`, once they are what it lists and the compiler
 * that built them also built `own`, this build's.
 */
async function publishedPackages({ kind, entry, folder, own, officialKey, download }) {
  const bytes = await Promise.all(KNOWN_TRIPLES.map((triple) => download(entry.targets[triple].url)));
  const packages = Object.fromEntries(KNOWN_TRIPLES.map((triple, index) => [triple, bytes[index]]));
  const from = { baseUrl: folder, devVersion: entry.version };
  if (!isDeepStrictEqual(catalogEntry(entry.id, kind, packages, officialKey, from), entry)) {
    throw new Error('the published packages are not the ones its entry lists');
  }
  if (KNOWN_TRIPLES.some((triple) => compilerOf(packages[triple]) !== compilerOf(own[triple]))) {
    throw new Error('another compiler built the published one');
  }
  return packages;
}

/**
 * Writes both catalogs of the build at `version` to `directory`. `report` gets a line for the
 * workflow log about each plugin: a warning when it could not be compared. Throws when a plugin that
 * did not change cannot be kept because the host does not hand over its published packages.
 */
export async function writeDevCatalogs({
  repo, version, commit, attempt, baseUrl, directory, officialKey, readInputs = pluginInputs, download = fetchPackage, report = console.log,
}) {
  const build = { baseUrl: buildFolder(version, commit, attempt, baseUrl), devVersion: version };
  const feed = openFeed(repo);
  const inputsOf = inputsReader(repo, readInputs);

  for (const [kind, file] of Object.entries(CATALOG_FILES)) {
    const packages = readPackages(directory, kind);
    // First as if all of it were new: a build with a missing or unsigned package fails, even where
    // that package would not be listed.
    const { plugins } = JSON.parse(buildCatalog({ kind, ...build, packages, officialKey }));
    const entryOf = publishedEntries(file, feed, officialKey);
    const kept = {};
    for (const plugin of plugins) {
      const { id } = plugin;
      const isNew = `The ${id} plugin is published at ${version}`;
      try {
        const entry = entryOf(id);
        const made = pluginBuild(entry, baseUrl);
        checkComparable(entry, plugin, version);
        const changed = changedInputs(inputsOf(made.commit, id), inputsOf(commit, id));
        if (changed.length) {
          report(oneLine(`::notice::${isNew}: ${named(changed)}.`));
          continue;
        }
        packages[id] = await publishedPackages({ kind, entry, folder: made.folder, own: packages[id], officialKey, download });
        kept[id] = { version: entry.version, baseUrl: made.folder };
        report(`::notice::The ${id} plugin stays at ${entry.version}: nothing it is built from changed.`);
      } catch (error) {
        if (error instanceof DownloadFailed) {
          report(oneLine(`::error::The ${id} plugin did not change, but ${error.message}. Nothing is published. Run the failed jobs of this workflow again.`));
          throw error;
        }
        report(oneLine(`::warning::${isNew}, since it could not be compared: ${error.message}`));
      }
    }
    for (const id of Object.keys(kept)) {
      for (const triple of KNOWN_TRIPLES) writeFileSync(join(directory, packageAssetName(triple, id)), packages[id][triple]);
    }
    writeFileSync(join(directory, file), buildCatalog({ kind, ...build, packages, officialKey, kept }));
  }
}

if (isMain(import.meta.url)) {
  const [version, commit, attempt, baseUrl, directory] = process.argv.slice(2);
  await writeDevCatalogs({ repo: '.', version, commit, attempt, baseUrl, directory, officialKey: devKeyText() });
}
