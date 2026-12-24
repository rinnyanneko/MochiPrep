// A Dev feed for the tests of dev-catalogs.mjs. Test support only.
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fetchPackage, writeDevCatalogs } from './dev-catalogs.mjs';
import { buildFolder } from './dev-update.mjs';
import { generateKey, publicKeyText, sign } from './minisign.mjs';
import { pluginInputs } from './plugin-inputs.mjs';
import { buildPackage } from './plugin-package.mjs';
import { CATALOG_FILES, buildCatalog, packageAssetName } from './plugins-catalog.mjs';
import { CRATES, fixtureMetadata, pluginRepo } from './plugins-fixture.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';

export const BASE = 'https://updates.example.com/packages';
const KEY = generateKey();
const OFFICIAL_KEY = publicKeyText(KEY.publicKey, KEY.keyId);
const RUSTC = 'c'.repeat(40);
export const IDS = Object.keys(CRATES);
export const WIN = KNOWN_TRIPLES[0];
const STATIC = Object.fromEntries(Object.entries(CRATES)
  .map(([id, crate]) => [id, readFileSync(new URL(`../crates/${crate}/manifest.json`, import.meta.url), 'utf8')]));

/** Every plugin's package for every target at `version`. As in a real one, its bytes name the version. */
function packagesAt(version, { rustc = RUSTC, secret = KEY } = {}) {
  return Object.fromEntries(IDS.map((id) => [id, Object.fromEntries(KNOWN_TRIPLES.map((target) => [target, Buffer.from(buildPackage({
    exe: Buffer.from(`${id} ${target} ${version} /rustc/${rustc}/library/core`), staticManifest: STATIC[id], target, devVersion: version, secret,
  }))]))]));
}

/** A repository with a Dev feed, and the packages its host serves by URL. */
export function world(t) {
  const repo = pluginRepo(t);
  // Its own origin, so what is fetched is what the test committed.
  repo.git(['remote', 'add', 'origin', repo.dir]);
  const feed = repo.branch('update-feed');
  const served = new Map();
  let run = 0;
  // Read once for each commit: checking one out is what takes the time.
  const inputs = new Map();
  const readInputs = (repository, commit) => {
    if (!inputs.has(commit)) inputs.set(commit, pluginInputs(repository, commit, fixtureMetadata));
    return inputs.get(commit);
  };

  /** Puts the two catalog texts, by kind, in the feed. */
  const setFeed = (textOf, signer = KEY) => feed.commit(Object.fromEntries(Object.entries(CATALOG_FILES).flatMap(([kind, file]) => {
    const catalog = textOf(kind);
    return [[`dev/${file}`, catalog], [`dev/${file}.minisig`, sign(Buffer.from(catalog), signer, 'timestamp:1')]];
  })));

  /** Publishes a build of `commit`, as a run whose catalogs list every plugin as new. */
  const publish = (commit, version, { signer = KEY, edit = (catalog) => catalog, ...options } = {}) => {
    const packages = packagesAt(version, options);
    const baseUrl = buildFolder(version, commit, '1', BASE);
    for (const id of IDS) for (const target of KNOWN_TRIPLES) served.set(`${baseUrl}/${packageAssetName(target, id)}`, packages[id][target]);
    setFeed((kind) => edit(buildCatalog({ kind, baseUrl, devVersion: version, packages, officialKey: OFFICIAL_KEY })), signer);
    return packages;
  };

  /**
   * What the `plugins` job lists for a build of `commit`: each plugin's version, and the report.
   * `answer` may give the host's answer to a download in place of the package served there.
   */
  const build = async (commit, version, { repository = repo.dir, broken, answer = () => undefined, lines = [], ...options } = {}) => {
    run += 1;
    const directory = join(repo.dir, `packages-${run}`);
    mkdirSync(directory);
    const packages = packagesAt(version, options);
    if (broken) packages[broken][WIN] = Buffer.from('broken');
    for (const id of IDS) for (const target of KNOWN_TRIPLES) writeFileSync(join(directory, packageAssetName(target, id)), packages[id][target]);
    const get = async (url) => answer(url) ?? (served.has(url) ? { status: 200, body: served.get(url) } : { status: 404 });
    await writeDevCatalogs({
      repo: repository, version, commit, attempt: '1', baseUrl: BASE, directory, officialKey: OFFICIAL_KEY, readInputs,
      download: (url) => fetchPackage(url, { get, wait: async () => {} }),
      report: (line) => lines.push(line),
    });
    const catalogs = Object.values(CATALOG_FILES).map((file) => JSON.parse(readFileSync(join(directory, file), 'utf8')));
    const plugins = catalogs.flatMap((catalog) => catalog.plugins);
    return {
      plugins, lines, packages,
      /** Publishes what this build lists: only its new packages are uploaded. */
      publish: () => {
        for (const { id, targets } of plugins) {
          for (const target of KNOWN_TRIPLES) if (!served.has(targets[target].url)) served.set(targets[target].url, packages[id][target]);
        }
        setFeed((kind) => readFileSync(join(directory, CATALOG_FILES[kind]), 'utf8'));
      },
      versions: Object.fromEntries(plugins.map(({ id, version: listed }) => [id, listed])),
      file: (id, target = WIN) => readFileSync(join(directory, packageAssetName(target, id))),
    };
  };
  return { repo, feed, served, publish, build };
}
