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
const officialKey = publicKeyText(key.publicKey, key.keyId);

/** The package `tauri signer` and plugin-package would make for `exe`, signed at `time`. */
function signedAt(exe, time) {
  const manifest = signedManifestText(okxManifest, exe, TARGET);
  const tauriSig = Buffer.from(sign(Buffer.from(manifest), key, `timestamp:${time}\tfile:manifest.json`)).toString('base64');
  return buildPackage({ exe, staticManifest: okxManifest, target: TARGET, tauriSig, officialKey });
}

test('the same build signed at another time is the same build', () => {
  const exe = Buffer.from('plugin');
  const first = signedAt(exe, 1764288000);
  const again = signedAt(exe, 1764288999);
  assert.notEqual(first, again);
  assert.equal(buildDifference(first, again, officialKey), null);
});

test('another executable or manifest is a different build', () => {
  const first = signedAt(Buffer.from('plugin'), 1764288000);
  // Another executable changes the manifest's sha256 too; the manifest is compared first.
  assert.equal(buildDifference(first, signedAt(Buffer.from('rebuilt'), 1764288000), officialKey), 'its manifest differs');
  const swapped = JSON.stringify({ ...JSON.parse(first), executable: Buffer.from('other').toString('base64') });
  assert.equal(buildDifference(first, swapped, officialKey), 'its executable differs');
  assert.throws(() => buildDifference('not json', first, officialKey), /draft package is not JSON/);
  assert.throws(() => buildDifference(first, '{"format":2}', officialKey), /built package is not a \.mochiplugin package/);
});

test('a draft package not signed by the official key is never kept', () => {
  const exe = Buffer.from('plugin');
  const built = signedAt(exe, 1764288000);
  const other = generateKey();
  const pkg = JSON.parse(signedAt(exe, 1764288111));
  const foreign = JSON.stringify({ ...pkg, signature: sign(Buffer.from(pkg.manifest), other, 'timestamp:1	file:manifest.json') });
  const NOT_OFFICIAL = "the draft's package is not signed by the official key";
  assert.equal(buildDifference(foreign, built, officialKey), NOT_OFFICIAL);
  assert.equal(buildDifference(JSON.stringify({ ...pkg, signature: '' }), built, officialKey), NOT_OFFICIAL);
  const { signature: _dropped, ...unsigned } = pkg;
  assert.equal(buildDifference(JSON.stringify(unsigned), built, officialKey), NOT_OFFICIAL);
});

// The CLI checks against the real updater key, which no test can sign with: a package signed by a
// test key is refused as not official, and a same-bytes rerun never reaches this script.
test('the CLI refuses a draft package not signed by the official key', () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'plugin-asset-'));
  const exe = Buffer.from('plugin');
  const draft = path.join(dir, 'draft.mochiplugin');
  const same = path.join(dir, 'same.mochiplugin');
  const other = path.join(dir, 'other.mochiplugin');
  writeFileSync(draft, signedAt(exe, 1764288000));
  writeFileSync(same, signedAt(exe, 1764288111));
  writeFileSync(other, signedAt(Buffer.from('rebuilt'), 1764288000));
  const run = (built) => execFileSync(process.execPath, [SCRIPT, '--draft', draft, '--built', built], { encoding: 'utf8', stdio: 'pipe' });
  for (const built of [same, other]) {
    assert.throws(() => run(built), (error) => error.status === 1 && /not signed by the official key/.test(error.stderr));
  }
});
