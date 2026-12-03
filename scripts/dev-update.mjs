import { copyFileSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { isMain } from './is-main.mjs';
import { manifest, updaterBundles, versionOfTag } from './updater-manifest.mjs';

const DEV_VERSION = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)-dev\.([1-9]\d*)$/;

export function devVersion(stableTag, runNumber) {
  const [major, minor, patch] = versionOfTag(stableTag).split('.').map(Number);
  if (major > 255 || minor > 255 || patch >= 65535 || !/^[1-9]\d*$/.test(runNumber)) {
    throw new Error('Stable version or Dev run number is out of range');
  }
  return `${major}.${minor}.${patch + 1}-dev.${runNumber}`;
}

export function buildDevManifest({ version, commit, attempt, baseUrl, ...input }) {
  if (!DEV_VERSION.test(version)) throw new Error('Invalid Dev version');
  if (!/^[a-f0-9]{40}$/.test(commit)) throw new Error('Invalid commit SHA');
  if (!/^[1-9]\d*$/.test(attempt)) throw new Error('Invalid Dev build attempt');
  const root = new URL(baseUrl);
  if (root.protocol !== 'https:' || root.username || root.password || root.search || root.hash) {
    throw new Error('Expected an HTTPS download base without credentials, query or fragment');
  }
  root.pathname = `${root.pathname.replace(/\/$/, '')}/dev/builds/${commit}/${version}/${attempt}/`;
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

function prepare(version, commit, attempt, baseUrl, directory, out) {
  mkdirSync(out, { recursive: true });
  const assets = [];
  const signatures = {};
  for (const { os, arch, asset } of updaterBundles(version)) {
    const source = packageFiles(join(directory, `bundle-${TARGETS[os][arch]}`), asset);
    copyFileSync(source, join(out, asset));
    copyFileSync(`${source}.sig`, join(out, `${asset}.sig`));
    signatures[`${asset}.sig`] = readFileSync(`${source}.sig`, 'utf8');
    assets.push(asset, `${asset}.sig`);
  }
  const result = buildDevManifest({ version, commit, attempt, baseUrl, assets, signatures });
  writeFileSync(join(out, 'latest.json'), JSON.stringify(result, null, 2) + '\n');
}

// Positive only when the next manifest is a newer Dev build of a different commit.
export function shouldPublish(current, next) {
  if (!current) return true;
  const parse = (version) => {
    const match = DEV_VERSION.exec(version);
    if (!match) throw new Error(`Invalid Dev version: ${version}`);
    return match.slice(1).map(BigInt);
  };
  const left = parse(current.version);
  const right = parse(next.version);
  const firstDifference = right.findIndex((part, index) => part !== left[index]);
  return current.commit !== next.commit && firstDifference !== -1 && right[firstDifference] > left[firstDifference];
}

if (isMain(import.meta.url)) {
  const [command, ...args] = process.argv.slice(2);
  switch (command) {
    case 'version': console.log(devVersion(...args)); break;
    case 'prepare': prepare(...args); break;
    case 'should-publish': {
      const [current, next] = args.map((file) => JSON.parse(readFileSync(file, 'utf8')));
      process.exitCode = shouldPublish(current, next) ? 0 : 3;
      break;
    }
    default: throw new Error(`Unknown dev-update command: ${command}`);
  }
}
