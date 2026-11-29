import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { generateKey, publicKeyText, sign } from './minisign.mjs';
import { buildDifference } from './plugin-asset.mjs';
import { buildPackage, signedManifestText } from './plugin-package.mjs';

const SCRIPT = fileURLToPath(new URL('./plugin-asset.mjs', import.meta.url));
const okxManifest = readFileSync(fileURLToPath(new URL('../crates/mochi-exchange-okx/manifest.json', import.meta.url)), 'utf8');
const TARGET = 'x86_64-pc-windows-msvc';
const key = generateKey();

/** The package `tauri signer` and plugin-package would make for `exe`, signed at `time`. */
function signedAt(exe, time) {
  const manifest = signedManifestText(okxManifest, exe, TARGET);
  const tauriSig = Buffer.from(sign(Buffer.from(manifest), key, `timestamp:${time}\tfile:manifest.json`)).toString('base64');
  return buildPackage({ exe, staticManifest: okxManifest, target: TARGET, tauriSig, officialKey: publicKeyText(key.publicKey, key.keyId) });
}

test('the same build signed at another time is the same build', () => {
  const exe = Buffer.from('plugin');
  const first = signedAt(exe, 1764288000);
  const again = signedAt(exe, 1764288999);
  assert.notEqual(first, again);
  assert.equal(buildDifference(first, again), null);
});

test('another executable or manifest is a different build', () => {
  const first = signedAt(Buffer.from('plugin'), 1764288000);
  // Another executable changes the manifest's sha256 too; the manifest is compared first.
  assert.equal(buildDifference(first, signedAt(Buffer.from('rebuilt'), 1764288000)), 'its manifest differs');
  const swapped = JSON.stringify({ ...JSON.parse(first), executable: Buffer.from('other').toString('base64') });
  assert.equal(buildDifference(first, swapped), 'its executable differs');
  assert.throws(() => buildDifference('not json', first), /draft package is not JSON/);
  assert.throws(() => buildDifference(first, '{"format":2}'), /built package is not a \.mochiplugin package/);
});

test('the CLI keeps the same build and refuses a different one', () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'plugin-asset-'));
  const exe = Buffer.from('plugin');
  const draft = path.join(dir, 'draft.mochiplugin');
  const same = path.join(dir, 'same.mochiplugin');
  const other = path.join(dir, 'other.mochiplugin');
  writeFileSync(draft, signedAt(exe, 1764288000));
  writeFileSync(same, signedAt(exe, 1764288111));
  writeFileSync(other, signedAt(Buffer.from('rebuilt'), 1764288000));
  const run = (built) => execFileSync(process.execPath, [SCRIPT, '--draft', draft, '--built', built], { encoding: 'utf8', stdio: 'pipe' });
  assert.match(run(same), /keeping it/);
  assert.throws(() => run(other), (error) => error.status === 1 && /a different build of this package: its manifest differs/.test(error.stderr));
});
