#!/usr/bin/env node
// Writes an official plugin catalog (`plugins.json`: exchange plugins, `integrations.json`:
// integration plugins) for one draft release, once, after every
// build leg has uploaded its plugin packages, and turns Tauri's signature of it into the `.minisig`
// the core reads. The format is the one crates/mochi-server/src/runtime/catalog.rs reads.
//
//   node scripts/plugins-catalog.mjs --tag vX.Y.Z --packages <dir> --out plugins.json
//   node scripts/plugins-catalog.mjs --kind integration --tag vX.Y.Z --packages <dir> --out integrations.json
//   node scripts/plugins-catalog.mjs --catalog plugins.json --tauri-sig plugins.json.sig --out plugins.json.minisig
//
// With --dev-version X.Y.Z-dev.N, the signature is of a Dev catalog, by the key in
// $MOCHIPREP_DEV_UPDATER_PUBKEY. scripts/dev-catalogs.mjs writes those catalogs.
//
// <dir> holds `<id>-<triple>.mochiplugin` (`okx-...`, `bybit-...`, `binance-...`, `discord-...`, `telegram-...`) for every shipped target. Each package must be signed by
// the official key (the updater key) and built for its own target, so a catalog never lists a
// package the core would refuse. The URLs name the tag, not `latest`: a catalog then never points
// at another release's packages.
import { createHash } from 'node:crypto';
import path from 'node:path';
import { parseArgs } from 'node:util';
import { isMain } from './is-main.mjs';
import { DEV_VERSION, channelKeyText, officialKeyText } from './plugin-package.mjs';
import { verify } from './minisign.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';
import { RELEASES_URL, versionOfTag } from './updater-manifest.mjs';
import { oneLine, readCliFile, writeCliFile } from './cli-paths.mjs';

export const CATALOG_FORMAT = 1;

/** The plugins the official exchange catalog lists, in the order it lists them. */
export const PLUGIN_IDS = ['okx', 'bybit', 'binance'];

/** As PLUGIN_IDS, of the integration catalog. */
export const INTEGRATION_IDS = ['discord', 'telegram'];

/** The catalog file of each kind. */
export const CATALOG_FILES = { exchange: 'plugins.json', integration: 'integrations.json' };

/** The plugins a catalog of `kind` lists. */
export function idsOfKind(kind) {
  if (kind === 'exchange') return PLUGIN_IDS;
  if (kind === 'integration') return INTEGRATION_IDS;
  throw new Error('--kind must be exchange or integration');
}

/** The release asset of plugin `id`'s package for `triple`. */
export function packageAssetName(triple, id = 'okx') {
  return `${id}-${triple}.mochiplugin`;
}

/** Where release `tag` serves plugin `id`'s package for `triple`. */
export function packageUrl(tag, triple, id = 'okx') {
  return `${RELEASES_URL}/download/${tag}/${packageAssetName(triple, id)}`;
}

const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');

/** The signed manifest of `bytes`, once it verifies under `officialKey` and is built for `triple`. */
function checkedManifest(bytes, triple, id, kind, officialKey) {
  const name = packageAssetName(triple, id);
  let pkg;
  try {
    pkg = JSON.parse(Buffer.from(bytes).toString('utf8'));
  } catch {
    throw new Error(`${name} is not a .mochiplugin package`);
  }
  if (typeof pkg.manifest !== 'string' || typeof pkg.signature !== 'string' || typeof pkg.executable !== 'string') {
    throw new TypeError(`${name} is not a .mochiplugin package`);
  }
  if (!verify(Buffer.from(pkg.manifest), pkg.signature, officialKey)) {
    throw new Error(`${name} is not signed by the official key`);
  }
  const manifest = JSON.parse(pkg.manifest);
  if (manifest.target !== triple) throw new Error(`${name} is built for ${manifest.target}`);
  if (manifest.executable_sha256 !== sha256(Buffer.from(pkg.executable, 'base64'))) {
    throw new Error(`${name}'s executable does not match its manifest`);
  }
  // An exchange plugin's manifest names no kind.
  const found = manifest.kind ?? 'exchange';
  if (found !== kind) throw new Error(`${name} is an ${found} plugin, not an ${kind} plugin`);
  if (manifest.id !== id) throw new Error(`${name} is the ${manifest.id} plugin`);
  return manifest;
}

/** Where each package is: under release `tag`, or, for the Dev channel, in the folder `baseUrl`. */
function packageUrls({ tag, baseUrl, devVersion }) {
  if (!devVersion) {
    versionOfTag(tag);
    return (triple, id) => packageUrl(tag, triple, id);
  }
  if (!DEV_VERSION.test(devVersion)) throw new Error('expected a Dev version like 0.2.2-dev.31');
  const base = new URL(baseUrl);
  if (base.protocol !== 'https:' || base.username || base.password || base.search || base.hash) {
    throw new Error('expected an HTTPS --base-url without credentials, query or fragment');
  }
  const folder = base.href.replace(/\/$/, '');
  return (triple, id) => `${folder}/${packageAssetName(triple, id)}`;
}

/**
 * The catalog's entry of plugin `id`, from its package `own` for every shipped triple. A missing one is
 * an error, as is a package that does not verify under `officialKey`. `from`: see `packageUrls`.
 */
export function catalogEntry(id, kind, own, officialKey, from) {
  const urlOf = packageUrls(from);
  const { devVersion } = from;
  const missing = KNOWN_TRIPLES.filter((triple) => !own?.[triple]);
  if (missing.length) throw new Error(`missing the ${id} package for ${missing.join(', ')}`);
  let plugin;
  for (const triple of KNOWN_TRIPLES) {
    const bytes = own[triple];
    const manifest = checkedManifest(bytes, triple, id, kind, officialKey);
    if (devVersion && manifest.version !== devVersion) {
      throw new Error(`${packageAssetName(triple, id)} is not version ${devVersion}`);
    }
    const about = {
      id: manifest.id,
      name: manifest.name,
      version: manifest.version,
      protocol_version: manifest.protocol_version,
    };
    if (!plugin) {
      plugin = { ...about, targets: {} };
    } else if (Object.entries(about).some(([key, value]) => plugin[key] !== value)) {
      throw new Error(`${packageAssetName(triple, id)} is ${JSON.stringify(about)}, unlike the other targets`);
    }
    plugin.targets[triple] = { url: urlOf(triple, id), sha256: sha256(bytes) };
  }
  return plugin;
}

/**
 * The catalog text of `kind` for `tag`, or for the Dev build `devVersion` in `baseUrl`. `packages` maps
 * each plugin id to a map of every shipped triple to its package's bytes. `kept` gives the version and
 * folder of each plugin that a Dev build takes from an earlier one (scripts/dev-catalogs.mjs).
 */
export function buildCatalog({ tag, baseUrl, devVersion, packages, officialKey, kind = 'exchange', kept = {} }) {
  if (!devVersion && Object.keys(kept).length) throw new Error('only a Dev catalog keeps plugins of an earlier build');
  const plugins = idsOfKind(kind).map((id) => catalogEntry(id, kind, packages[id], officialKey,
    kept[id] ? { baseUrl: kept[id].baseUrl, devVersion: kept[id].version } : { tag, baseUrl, devVersion }));
  return `${JSON.stringify({ format: CATALOG_FORMAT, plugins }, null, 2)}\n`;
}

/** The `.minisig` text: Tauri's `.sig` (base64 of minisign text), checked over `catalog`. */
export function catalogSignature(catalog, tauriSig, officialKey) {
  const text = Buffer.from(String(tauriSig).trim(), 'base64').toString('utf8');
  if (!verify(Buffer.from(catalog), text, officialKey)) {
    throw new Error('the catalog signature does not verify against the catalog and the official key');
  }
  return text;
}

/** Every package of `kind` in `directory`, by plugin and target. Missing ones are left out. */
export function readPackages(directory, kind = 'exchange') {
  const packages = {};
  for (const id of idsOfKind(kind)) {
    packages[id] = {};
    for (const triple of KNOWN_TRIPLES) {
      try {
        packages[id][triple] = readCliFile('packages', path.join(directory, packageAssetName(triple, id)));
      } catch (error) {
        // A missing file is reported with every other missing target by buildCatalog; anything
        // else, such as a --packages outside the allowed places, is the real failure.
        if (error.code !== 'ENOENT') throw error;
      }
    }
  }
  return packages;
}

if (isMain(import.meta.url)) {
  const { values } = parseArgs({
    options: {
      kind: { type: 'string' },
      tag: { type: 'string' },
      'dev-version': { type: 'string' },
      packages: { type: 'string' },
      catalog: { type: 'string' },
      'tauri-sig': { type: 'string' },
      out: { type: 'string' },
    },
  });
  try {
    if (!values.out) throw new Error('--out is required');
    const devVersion = values['dev-version'];
    if (values.catalog || values['tauri-sig']) {
      if (!values.catalog || !values['tauri-sig'] || values.kind || values.tag || values.packages) {
        throw new Error('--catalog and --tauri-sig go together, without --kind, --tag and --packages');
      }
      const catalog = readCliFile('catalog', values.catalog);
      writeCliFile('out', values.out, catalogSignature(catalog, readCliFile('tauri-sig', values['tauri-sig'], 'utf8'), channelKeyText(devVersion)));
    } else {
      if (!values.packages || !values.tag || devVersion) {
        throw new Error('--packages and --tag are required, without --dev-version');
      }
      const kind = values.kind ?? 'exchange';
      const packages = readPackages(values.packages, kind);
      writeCliFile('out', values.out, buildCatalog({ kind, tag: values.tag, packages, officialKey: officialKeyText() }));
    }
  } catch (error) {
    console.error(`plugins-catalog: ${oneLine(error.message)}`);
    process.exit(1);
  }
}
