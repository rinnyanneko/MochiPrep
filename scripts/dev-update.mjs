import { copyFileSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { oneLine } from './cli-paths.mjs';
import { isMain } from './is-main.mjs';
import { verify } from './minisign.mjs';
import { DEV_VERSION } from './plugin-package.mjs';
import { CATALOG_FILES, buildCatalog, idsOfKind, packageAssetName, readPackages } from './plugins-catalog.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';
import { splitLarge } from './update-parts.mjs';
import { manifest, updaterBundles, versionOfTag } from './updater-manifest.mjs';

export function devVersion(stableTag, runNumber) {
  const [major, minor, patch] = versionOfTag(stableTag).split('.').map(Number);
  if (major > 255 || minor > 255 || patch >= 65535 || !/^[1-9]\d*$/.test(runNumber)) {
    throw new Error('Stable version or Dev run number is out of range');
  }
  return `${major}.${minor}.${patch + 1}-dev.${runNumber}`;
}

function devParts(version) {
  const match = DEV_VERSION.exec(version);
  if (!match) throw new Error(`Invalid Dev version: ${version}`);
  return match.slice(1).map(BigInt);
}

function compareParts(left, right) {
  const index = left.findIndex((part, i) => part !== right[i]);
  return index === -1 ? 0 : left[index] > right[index] ? 1 : -1;
}

export function nextDevVersion(releases, runNumber, published) {
  const stable = releases.filter(({ draft, prerelease, tag_name }) =>
    !draft && !prerelease && /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(tag_name));
  const tag = stable.map(({ tag_name }) => tag_name).sort((left, right) =>
    compareParts(right.slice(1).split('.').map(BigInt), left.slice(1).split('.').map(BigInt)))[0];
  if (!tag) throw new Error('No published Stable SemVer release');
  const next = devVersion(tag, runNumber);
  if (!published) return next;
  const floor = devParts(published.version);
  if (compareParts(devParts(next), floor) > 0) return next;
  const sequence = BigInt(runNumber) > floor[3] ? BigInt(runNumber) : floor[3] + 1n;
  return `${floor.slice(0, 3).join('.')}-dev.${sequence}`;
}

/** The folder one build attempt is published in. Its files never change once there. */
export function buildFolder(version, commit, attempt, baseUrl) {
  if (!DEV_VERSION.test(version)) throw new Error('Invalid Dev version');
  if (!/^[a-f0-9]{40}$/.test(commit)) throw new Error('Invalid commit SHA');
  if (!/^[1-9]\d*$/.test(attempt)) throw new Error('Invalid Dev build attempt');
  // Normalized as plugins-catalog does, so the two always name the same folder.
  return `${new URL(baseUrl).href.replace(/\/$/, '')}/${version}-${commit}-r${attempt}`;
}

/**
 * The build that made a catalog's plugin, as the address of its packages names it: `folder` and
 * `commit`. All of them are in one folder under `baseUrl`, of a build at the plugin's version.
 */
export function pluginBuild({ id, version, targets }, baseUrl) {
  const [folder, ...others] = new Set(Object.values(targets).map(({ url }) => url.slice(0, url.lastIndexOf('/'))));
  const [, commit, attempt] = /-([a-f0-9]{40})-r(\d+)$/.exec(folder) ?? [];
  if (others.length || !commit || folder !== buildFolder(version, commit, attempt, baseUrl)) {
    throw new Error(`the address of the ${id} plugin names no build of it`);
  }
  return { folder, commit };
}

/**
 * Whether the build at `version` may list a plugin made at `published`: an earlier build, for the same
 * next Stable. Once another Stable is out, its own plugins would be newer than the kept one.
 */
export function mayKeep(version, published) {
  const [next, kept] = [devParts(version), devParts(published)];
  return compareParts(next.slice(0, 3), kept.slice(0, 3)) === 0 && kept[3] < next[3];
}

/** The catalog in `text`, once `signature` verifies under the Dev key `key`. */
export function verifiedCatalog(file, text, signature, key) {
  if (!verify(Buffer.from(text), signature, key)) {
    throw new Error(`${file} does not verify with the configured Dev updater key`);
  }
  return JSON.parse(text);
}

export function buildDevManifest({ version, commit, attempt, baseUrl, ...input }) {
  if (!DEV_VERSION.test(version)) throw new Error('Invalid Dev version');
  if (!/^[a-f0-9]{40}$/.test(commit)) throw new Error('Invalid commit SHA');
  if (!/^[1-9]\d*$/.test(attempt)) throw new Error('Invalid Dev build attempt');
  const root = new URL(baseUrl);
  if (root.protocol !== 'https:' || root.username || root.password || root.search || root.hash) {
    throw new Error('Expected an HTTPS download base without credentials, query or fragment');
  }
  root.pathname = `${root.pathname.replace(/\/$/, '')}/${version}-${commit}-r${attempt}/`;
  return manifest({ ...input, version, commit, baseUrl: root, requireVersion: true,
    notes: `MochiPrep Dev ${commit}`, label: `Dev build ${version}` });
}

function packageFiles(directory, asset) {
  const sourceName = asset.endsWith('.app.tar.gz') ? 'MochiPrep.app.tar.gz' : asset;
  const candidates = readdirSync(directory, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile() && entry.name === sourceName)
    .map((entry) => join(entry.parentPath, entry.name));
  if (candidates.length !== 1) throw new Error(`Expected one ${sourceName} in ${directory}`);
  return candidates[0];
}

const TARGETS = {
  windows: { x86_64: 'x86_64-pc-windows-msvc', aarch64: 'aarch64-pc-windows-msvc' },
  darwin: { x86_64: 'x86_64-apple-darwin', aarch64: 'aarch64-apple-darwin' },
  linux: { x86_64: 'x86_64-unknown-linux-gnu', aarch64: 'aarch64-unknown-linux-gnu' },
};

export function prepare(version, commit, attempt, baseUrl, directory, out, publicKey, splitOptions) {
  const key = Buffer.from(publicKey ?? '', 'base64').toString('utf8');
  mkdirSync(out, { recursive: true });
  const assets = [];
  const signatures = {};
  const parts = {};
  for (const { os, arch, asset } of updaterBundles(version)) {
    const source = packageFiles(join(directory, `bundle-${TARGETS[os][arch]}`), asset);
    const signature = readFileSync(`${source}.sig`, 'utf8');
    if (!verify(readFileSync(source), Buffer.from(signature, 'base64').toString('utf8'), key)) {
      throw new Error(`${asset} does not verify with the configured Dev updater key`);
    }
    copyFileSync(source, join(out, asset));
    copyFileSync(`${source}.sig`, join(out, `${asset}.sig`));
    const split = splitLarge(out, asset, splitOptions);
    if (split) parts[asset] = split;
    signatures[`${asset}.sig`] = signature;
    assets.push(asset, `${asset}.sig`);
  }
  const result = buildDevManifest({ version, commit, attempt, baseUrl, assets, signatures, parts });
  writeFileSync(join(out, 'latest.json'), JSON.stringify(result, null, 2) + '\n');
}

/** Checks the catalog of `kind` in `directory`, and returns the files to publish with it. */
function checkedPlugins(kind, { version, commit, baseUrl, directory, key }) {
  const file = CATALOG_FILES[kind];
  const catalog = readFileSync(join(directory, file), 'utf8');
  const { plugins } = verifiedCatalog(file, catalog, readFileSync(join(directory, `${file}.minisig`), 'utf8'), key);
  // Each plugin is this build's, or one it kept from an earlier build. This build's may be of an
  // earlier attempt of this run than the one publishing it, as when only the publishing job is run
  // again. Its own folder is then where its packages belong.
  const listed = Object.fromEntries(plugins.map((plugin) => {
    const build = pluginBuild(plugin, baseUrl);
    if (!(plugin.version === version && build.commit === commit) && !mayKeep(version, plugin.version)) {
      throw new Error(`${file} is not of this build`);
    }
    return [plugin.id, { version: plugin.version, baseUrl: build.folder }];
  }));
  const packages = readPackages(directory, kind);
  // Every plugin at the version and folder it is listed with, so all that is left to differ is checked.
  if (buildCatalog({ kind, baseUrl, devVersion: version, packages, officialKey: key, kept: listed }) !== catalog) {
    throw new Error(`${file} does not list these packages`);
  }
  const names = idsOfKind(kind).flatMap((id) => KNOWN_TRIPLES.map((triple) => packageAssetName(triple, id)));
  return [file, `${file}.minisig`, ...names];
}

/**
 * Copies the plugin packages and their signed catalogs from `directory` to `out`, once each catalog
 * is the one these packages make: signed by the Dev key, complete, and of this very build but for the
 * plugins it kept. `checkKept` compares those with the feed.
 */
export function preparePlugins(version, commit, baseUrl, directory, out, publicKey) {
  const key = Buffer.from(publicKey ?? '', 'base64').toString('utf8');
  const names = Object.keys(CATALOG_FILES)
    .flatMap((kind) => checkedPlugins(kind, { version, commit, baseUrl, directory, key }));
  mkdirSync(out, { recursive: true });
  for (const name of names) copyFileSync(join(directory, name), join(out, name));
}

/**
 * Throws unless every plugin that the catalogs in `directory` kept from an earlier build is listed the
 * same way in `live`, the `dev` folder of the feed they are about to replace. A build that published
 * in between may have changed the plugin, and the kept one would take the owner back.
 */
export function checkKept(live, directory, version, publicKey) {
  const key = Buffer.from(publicKey ?? '', 'base64').toString('utf8');
  for (const file of Object.values(CATALOG_FILES)) {
    const kept = JSON.parse(readFileSync(join(directory, file), 'utf8')).plugins.filter((plugin) => plugin.version !== version);
    if (!kept.length) continue;
    let published = [];
    try {
      published = verifiedCatalog(file, readFileSync(join(live, file), 'utf8'), readFileSync(join(live, `${file}.minisig`), 'utf8'), key).plugins;
    } catch (error) {
      console.warn(`::warning::The published ${file} cannot be used: ${oneLine(error.message)}`);
    }
    for (const plugin of kept) {
      if (!published.some((entry) => isDeepStrictEqual(entry, plugin))) {
        throw new Error(`The ${plugin.id} plugin this build keeps is no longer the one in the Dev feed. Run all jobs of this workflow again.`);
      }
    }
  }
}

// Positive only when the next manifest is a newer Dev build of a different commit.
export function shouldPublish(current, next, channel = 'dev') {
  if (!current) return true;
  if (channel === 'stable') {
    const stableParts = (version) => versionOfTag(`v${version}`).split('.').map(BigInt);
    return compareParts(stableParts(next.version), stableParts(current.version)) > 0;
  }
  if (channel !== 'dev') throw new Error('Invalid update channel');
  return current.commit !== next.commit && compareParts(devParts(next.version), devParts(current.version)) > 0;
}

if (isMain(import.meta.url)) {
  const [command, ...args] = process.argv.slice(2);
  switch (command) {
    case 'version': {
      const [releases, runNumber, floor] = args;
      console.log(nextDevVersion(JSON.parse(readFileSync(releases, 'utf8')).flat(), runNumber,
        floor ? JSON.parse(readFileSync(floor, 'utf8')) : null));
      break;
    }
    case 'prepare': prepare(...args, process.env.MOCHIPREP_DEV_UPDATER_PUBKEY); break;
    case 'prepare-plugins': preparePlugins(...args, process.env.MOCHIPREP_DEV_UPDATER_PUBKEY); break;
    case 'check-kept': checkKept(...args, process.env.MOCHIPREP_DEV_UPDATER_PUBKEY); break;
    case 'should-publish': {
      const [current, next] = args.slice(0, 2).map((file) => JSON.parse(readFileSync(file, 'utf8')));
      if (!shouldPublish(current, next, args[2])) {
        console.warn(`::warning::Feed unchanged. Candidate ${next.version}, current ${current.version}.`);
        process.exitCode = 3;
      }
      break;
    }
    default: throw new Error(`Unknown dev-update command: ${command}`);
  }
}
