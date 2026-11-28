#!/usr/bin/env node
// Packs an exchange plugin executable into a signed `.mochiplugin` file: one JSON object,
// `{ format: 1, manifest, signature, publisher_key, executable }`. `manifest` is the manifest text
// the signature covers byte for byte, with `executable_sha256` and `target` added; the core
// checks both before every start (crates/mochi-plugin-host/src/package.rs).
//
//   node scripts/plugin-package.mjs --exe <path> --manifest <manifest.json> --target <triple>
//     --out <file> (--sign-key <minisign secret file> | --tauri-sig <path>)
//   node scripts/plugin-package.mjs --exe <path> --manifest <manifest.json> --target <triple>
//     --write-manifest <file>
//
// An official package is signed with the updater key. Its secret stays with `tauri signer`:
// write the manifest text with --write-manifest, sign that file with `tauri signer sign`, then
// pack with --tauri-sig <that .sig>. The text is the same both times, since it depends only on
// the executable, the manifest and the target, and the signature is checked against the updater
// key from crates/mochi-launcher/tauri.conf.json before the package is written.
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { parseArgs } from 'node:util';
import { isMain } from './is-main.mjs';
import { parseSecretKey, publicKeyText, sign, verify } from './minisign.mjs';

export const PACKAGE_FORMAT = 1;
const TAURI_CONF = new URL('../crates/mochi-launcher/tauri.conf.json', import.meta.url);

/** The manifest text the package signs: the static manifest plus the executable's hash and target. */
export function signedManifestText(staticManifest, exe, target) {
  const manifest = JSON.parse(staticManifest);
  if ('executable_sha256' in manifest || 'target' in manifest) {
    throw new Error('the manifest already names executable_sha256 or target; pass the static manifest');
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

/**
 * The package's JSON text. Signed by `secret` (a parsed minisign secret key), or by the Tauri
 * `.sig` content `tauriSig` (base64 of the signature text), which must verify under `officialKey`.
 */
export function buildPackage({ exe, staticManifest, target, secret, tauriSig, officialKey }) {
  if (!target) throw new Error('a target triple is required');
  const manifest = signedManifestText(staticManifest, exe, target);
  let signature;
  let publisherKey;
  if (secret) {
    signature = sign(Buffer.from(manifest), secret, `timestamp:${Math.floor(Date.now() / 1000)}\tfile:manifest.json`);
    publisherKey = publicKeyText(secret.publicKey, secret.keyId);
  } else if (tauriSig) {
    signature = Buffer.from(tauriSig.trim(), 'base64').toString('utf8');
    publisherKey = officialKey;
    if (!verify(Buffer.from(manifest), signature, publisherKey)) {
      throw new Error('the Tauri signature does not verify against the manifest text and the official key');
    }
  } else {
    throw new Error('sign with --sign-key or --tauri-sig');
  }
  return JSON.stringify({
    format: PACKAGE_FORMAT,
    manifest,
    signature,
    publisher_key: publisherKey,
    executable: exe.toString('base64'),
  });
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
    },
  });
  try {
    if (!values.exe || !values.manifest || !values.target) {
      throw new Error('--exe, --manifest and --target are required');
    }
    const exe = readFileSync(values.exe);
    const staticManifest = readFileSync(values.manifest, 'utf8');
    if (values['write-manifest']) {
      // Writing the text to sign and packing are separate steps; mixing them would leave it
      // unclear which one ran.
      if (values.out || values['sign-key'] || values['tauri-sig']) {
        throw new Error('--write-manifest only writes the manifest to sign; run it without --out, --sign-key and --tauri-sig');
      }
      writeFileSync(values['write-manifest'], signedManifestText(staticManifest, exe, values.target));
    } else {
      if (!values.out) throw new Error('--out is required');
      if (Boolean(values['sign-key']) === Boolean(values['tauri-sig'])) {
        throw new Error('pass exactly one of --sign-key and --tauri-sig');
      }
      const text = buildPackage({
        exe,
        staticManifest,
        target: values.target,
        secret: values['sign-key'] ? parseSecretKey(readFileSync(values['sign-key'], 'utf8')) : undefined,
        tauriSig: values['tauri-sig'] ? readFileSync(values['tauri-sig'], 'utf8') : undefined,
        officialKey: values['tauri-sig'] ? officialKeyText() : undefined,
      });
      writeFileSync(values.out, text);
    }
  } catch (error) {
    console.error(`plugin-package: ${error.message}`);
    process.exit(1);
  }
}
