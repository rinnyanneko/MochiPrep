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
// <dir> holds `<id>-<triple>.mochiplugin` (`okx-...`, `bybit-...`, `binance-...`, `discord-...`) for every shipped target. Each package must be signed by
// the official key (the updater key) and built for its own target, so a catalog never lists a
// package the core would refuse. The URLs name the tag, not `latest`: a catalog then never points
// at another release's packages.
import { createHash } from 'node:crypto';
import path from 'node:path';
import { parseArgs } from 'node:util';
import { isMain } from './is-main.mjs';
import { officialKeyText } from './plugin-package.mjs';
import { verify } from './minisign.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';
import { RELEASES_URL, versionOfTag } from './updater-manifest.mjs';
import { oneLine, readCliFile, writeCliFile } from './cli-paths.mjs';

export const CATALOG_FORMAT = 1;

/** The plugins the official exchange catalog lists, in the order it lists them. */
export const PLUGIN_IDS = ['okx', 'bybit', 'binance'];

/** As PLUGIN_IDS, of the integration catalog. */
export const INTEGRATION_IDS = ['discord'];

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

/**
 * The text of `tag`'s catalog of `kind`. `packages` maps each plugin id to a map of every shipped triple to
 * its package's bytes; a missing one is an error, as is a package that does not verify under
 * `officialKey`.
 */
export function buildCatalog({ tag, packages, officialKey, kind = 'exchange' }) {
  versionOfTag(tag);
  const plugins = idsOfKind(kind).map((id) => {
    const own = packages[id] ?? {};
    const missing = KNOWN_TRIPLES.filter((triple) => !own[triple]);
    if (missing.length) throw new Error(`missing the ${id} package for ${missing.join(', ')}`);
    let plugin;
    for (const triple of KNOWN_TRIPLES) {
      const bytes = own[triple];
      const manifest = checkedManifest(bytes, triple, id, kind, officialKey);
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
      plugin.targets[triple] = { url: packageUrl(tag, triple, id), sha256: sha256(bytes) };
    }
    return plugin;
  });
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

if (isMain(import.meta.url)) {
  const { values } = parseArgs({
    options: {
      kind: { type: 'string' },
      tag: { type: 'string' },
      packages: { type: 'string' },
      catalog: { type: 'string' },
      'tauri-sig': { type: 'string' },
      out: { type: 'string' },
    },
  });
  try {
    if (!values.out) throw new Error('--out is required');
    if (values.catalog || values['tauri-sig']) {
      if (!values.catalog || !values['tauri-sig'] || values.kind || values.tag || values.packages) {
        throw new Error('--catalog and --tauri-sig go together, without --kind, --tag and --packages');
      }
      const catalog = readCliFile('catalog', values.catalog);
      writeCliFile('out', values.out, catalogSignature(catalog, readCliFile('tauri-sig', values['tauri-sig'], 'utf8'), officialKeyText()));
    } else {
      if (!values.tag || !values.packages) throw new Error('--tag and --packages are required');
      const kind = values.kind ?? 'exchange';
      const packages = {};
      for (const id of idsOfKind(kind)) {
        packages[id] = {};
        for (const triple of KNOWN_TRIPLES) {
          try {
            packages[id][triple] = readCliFile('packages', path.join(values.packages, packageAssetName(triple, id)));
          } catch (error) {
            // A missing file is reported with every other missing target by buildCatalog; anything
            // else, such as a --packages outside the allowed places, is the real failure.
            if (error.code !== 'ENOENT') throw error;
          }
        }
      }
      writeCliFile('out', values.out, buildCatalog({ kind, tag: values.tag, packages, officialKey: officialKeyText() }));
    }
  } catch (error) {
    console.error(`plugins-catalog: ${oneLine(error.message)}`);
    process.exit(1);
  }
}
