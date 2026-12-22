#!/usr/bin/env node
// Packs an exchange or integration plugin executable into a signed `.mochiplugin` file: one JSON object,
// `{ format: 1, manifest, signature, publisher_key, executable }`. `manifest` is the manifest text
// the signature covers byte for byte, with `executable_sha256` and `target` added; the core
// checks both before every start (crates/mochi-plugin-host/src/package.rs).
//
//   node scripts/plugin-package.mjs --exe <path> --manifest <manifest.json> --target <triple>
//     --out <file> (--sign-key <minisign secret file> | --tauri-sig <path> | --unsigned)
//   node scripts/plugin-package.mjs --exe <path> --manifest <manifest.json> --target <triple>
//     --write-manifest <file>
//
// An official package is signed with the updater key. Its secret stays with `tauri signer`:
// write the manifest text with --write-manifest, sign that file with `tauri signer sign`, then
// pack with --tauri-sig <that .sig>. The text is the same both times, since it depends only on
// the executable, the manifest and the target, and the signature is checked against the updater
// key from crates/mochi-launcher/tauri.conf.json before the package is written.
//
// --dev-version <X.Y.Z-dev.N> packs a Dev build: the package carries that version, and the
// signature is checked against the Dev key in $MOCHIPREP_DEV_UPDATER_PUBKEY instead.
//
// --unsigned leaves the signature and publisher key empty: a build with no release key (CI on a
// pull request) still has a package to keep, and no core ever starts it. The memory gate signs
// such a package with a key of its own before it installs it (scripts/measure-memory.mjs).
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { parseArgs } from 'node:util';
import { workspaceVersion } from './check-version.mjs';
import { oneLine, readCliFile, writeCliFile } from './cli-paths.mjs';
import { isMain } from './is-main.mjs';
import { parseSecretKey, publicKeyText, sign, verify } from './minisign.mjs';

export const PACKAGE_FORMAT = 1;
export const DEV_VERSION = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)-dev\.([1-9]\d*)$/;
const TAURI_CONF = new URL('../crates/mochi-launcher/tauri.conf.json', import.meta.url);
const CARGO_TOML = new URL('../Cargo.toml', import.meta.url);

/**
 * Null when the static manifest's `version` is `version`, the workspace's, else why not. A
 * plugin built from this tree carries its version, so a package never claims another one.
 */
export function versionProblem(staticManifest, version) {
  const manifestVersion = JSON.parse(staticManifest).version;
  if (!version) return 'Cargo.toml has no [workspace.package] version';
  if (manifestVersion !== version) {
    // Only this tree's version is shown, never text read from the manifest file.
    return `the manifest's version is not the workspace version ${JSON.stringify(version)} ([workspace.package] in Cargo.toml); set the manifest's version to match`;
  }
  return null;
}

/**
 * The manifest text the package signs: the static manifest plus the executable's hash and target,
 * at `devVersion` for a Dev build.
 */
export function signedManifestText(staticManifest, exe, target, devVersion) {
  const manifest = JSON.parse(staticManifest);
  if ('executable_sha256' in manifest || 'target' in manifest) {
    throw new Error('the manifest already names executable_sha256 or target; pass the static manifest');
  }
  if (devVersion) {
    if (!DEV_VERSION.test(devVersion)) throw new Error('expected a Dev version like 0.2.2-dev.31');
    manifest.version = devVersion;
  }
  manifest.executable_sha256 = createHash('sha256').update(exe).digest('hex');
  manifest.target = target;
  return `${JSON.stringify(manifest, null, 2)}\n`;
}

/** The official key: the updater key, base64 of the minisign public key text. */
export function officialKeyText() {
  const conf = JSON.parse(readFileSync(TAURI_CONF, 'utf8'));
  return Buffer.from(conf.plugins.updater.pubkey, 'base64').toString('utf8');
}

/** The Dev channel's key, from the repository variable CI also compiles into Dev builds. */
export function devKeyText(env = process.env) {
  const key = Buffer.from(env.MOCHIPREP_DEV_UPDATER_PUBKEY ?? '', 'base64').toString('utf8');
  if (!key) throw new Error('MOCHIPREP_DEV_UPDATER_PUBKEY is not set');
  return key;
}

/** The key official packages of a build are signed with: the Dev one when it has a Dev version. */
export const channelKeyText = (devVersion) => (devVersion ? devKeyText() : officialKeyText());

/** The minisign signature of the manifest text `manifest` by `secret`. */
function signWith(manifest, secret) {
  return sign(Buffer.from(manifest), secret, `timestamp:${Math.floor(Date.now() / 1000)}\tfile:manifest.json`);
}

/**
 * The package's JSON text. Signed by `secret` (a parsed minisign secret key), or by the Tauri
 * `.sig` content `tauriSig` (base64 of the signature text), which must verify under `officialKey`.
 */
export function buildPackage({ exe, staticManifest, target, devVersion, secret, tauriSig, officialKey, unsigned }) {
  if (!target) throw new Error('a target triple is required');
  const manifest = signedManifestText(staticManifest, exe, target, devVersion);
  let signature;
  let publisherKey;
  if (secret) {
    signature = signWith(manifest, secret);
    publisherKey = publicKeyText(secret.publicKey, secret.keyId);
  } else if (tauriSig) {
    signature = Buffer.from(tauriSig.trim(), 'base64').toString('utf8');
    publisherKey = officialKey;
    if (!verify(Buffer.from(manifest), signature, publisherKey)) {
      throw new Error('the Tauri signature does not verify against the manifest text and the official key');
    }
  } else if (unsigned) {
    signature = '';
    publisherKey = '';
  } else {
    throw new Error('sign with --sign-key or --tauri-sig, or pass --unsigned');
  }
  return JSON.stringify({
    format: PACKAGE_FORMAT,
    manifest,
    signature,
    publisher_key: publisherKey,
    executable: exe.toString('base64'),
  });
}

/**
 * The package text `text` signed again by `secret` (a parsed minisign secret key): the same
 * manifest and executable, the signature and publisher key replaced. The package is then
 * third-party, whoever signed it before.
 */
export function resignPackage(text, secret) {
  const pkg = JSON.parse(text);
  if (pkg.format !== PACKAGE_FORMAT || typeof pkg.manifest !== 'string' || typeof pkg.executable !== 'string') {
    throw new Error('not a .mochiplugin package');
  }
  return JSON.stringify({
    ...pkg,
    signature: signWith(pkg.manifest, secret),
    publisher_key: publicKeyText(secret.publicKey, secret.keyId),
  });
}

/**
 * The secret key in `file`. Any failure is one fixed text, so nothing read from the key file can
 * reach a log; the minisign parser's own reasons are only shown for the two the owner can act on.
 */
function readSecretKey(value) {
  let text;
  try {
    text = readCliFile('sign-key', value, 'utf8');
  } catch (error) {
    if (/must be inside/.test(error.message)) throw error;
    throw new Error('the --sign-key file could not be read');
  }
  try {
    return parseSecretKey(text);
  } catch (error) {
    if (/encrypted/.test(error.message)) {
      throw new Error('encrypted minisign secret keys are not supported; make an unencrypted one (minisign -G -W)');
    }
    throw new Error('the --sign-key file is not a usable unencrypted minisign Ed25519 secret key');
  }
}

if (isMain(import.meta.url)) {
  const { values } = parseArgs({
    options: {
      exe: { type: 'string' },
      manifest: { type: 'string' },
      target: { type: 'string' },
      out: { type: 'string' },
      'sign-key': { type: 'string' },
      'tauri-sig': { type: 'string' },
      'write-manifest': { type: 'string' },
      'dev-version': { type: 'string' },
      unsigned: { type: 'boolean' },
    },
  });
  try {
    if (!values.exe || !values.manifest || !values.target) {
      throw new Error('--exe, --manifest and --target are required');
    }
    const exe = readCliFile('exe', values.exe);
    const staticManifest = readCliFile('manifest', values.manifest, 'utf8');
    const problem = versionProblem(staticManifest, workspaceVersion(readFileSync(CARGO_TOML, 'utf8')));
    if (problem) throw new Error(problem);
    if (values['write-manifest']) {
      // Writing the text to sign and packing are separate steps; mixing them would leave it
      // unclear which one ran.
      if (values.out || values['sign-key'] || values['tauri-sig'] || values.unsigned) {
        throw new Error('--write-manifest only writes the manifest to sign; run it without --out, --sign-key, --tauri-sig and --unsigned');
      }
      writeCliFile('write-manifest', values['write-manifest'], signedManifestText(staticManifest, exe, values.target, values['dev-version']));
    } else {
      if (!values.out) throw new Error('--out is required');
      if ([values['sign-key'], values['tauri-sig'], values.unsigned].filter(Boolean).length !== 1) {
        throw new Error('pass exactly one of --sign-key, --tauri-sig and --unsigned');
      }
      const text = buildPackage({
        exe,
        staticManifest,
        target: values.target,
        devVersion: values['dev-version'],
        secret: values['sign-key'] ? readSecretKey(values['sign-key']) : undefined,
        tauriSig: values['tauri-sig'] ? readCliFile('tauri-sig', values['tauri-sig'], 'utf8') : undefined,
        officialKey: values['tauri-sig'] ? channelKeyText(values['dev-version']) : undefined,
        unsigned: values.unsigned,
      });
      writeCliFile('out', values.out, text);
    }
  } catch (error) {
    console.error(`plugin-package: ${oneLine(error.message)}`);
    process.exit(1);
  }
}
