import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { shouldPublish } from './dev-update.mjs';
import { generateKey, publicKeyText, sign } from './minisign.mjs';
import { prepareStable } from './stable-update.mjs';
import { updaterBundles } from './updater-manifest.mjs';

test('Stable Forgejo bundles are version-bound and carry the original release publication time', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'mochi-stable-feed-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const source = join(root, 'github');
  const out = join(root, 'public');
  mkdirSync(source);
  const bytes = Buffer.from('signed installer');
  const key = generateKey();
  const publicKey = Buffer.from(publicKeyText(key.publicKey, key.keyId)).toString('base64');
  for (const { asset } of updaterBundles('1.0.0')) {
    writeFileSync(join(source, asset), bytes);
    writeFileSync(join(source, `${asset}.sig`),
      Buffer.from(sign(bytes, key, 'timestamp:1733097600\tversion:1.0.0')).toString('base64'));
  }
  const commit = 'a'.repeat(40);
  writeFileSync(join(source, 'latest.json'), JSON.stringify({ version: '1.0.0', commit }));
  const release = { tag_name: 'v1.0.0', draft: false, prerelease: false, published_at: '2026-12-07T12:00:00Z' };
  const base = 'https://code.example.org/api/packages/owner/generic/mochiprep-stable';
  prepareStable(release, base, source, out, publicKey);
  const result = JSON.parse(readFileSync(join(out, 'latest.json')));
  assert.equal(result.tag_name, 'v1.0.0');
  assert.equal(result.published_at, '2026-12-07T12:00:00.000Z');
  assert.equal(result.commit, commit);
  assert.equal(result.platforms['windows-x86_64-msi'].url,
    `${base}/v1.0.0/MochiPrep_1.0.0_x64_en-US.msi`);
  assert.throws(() => prepareStable({ ...release, draft: true }, base, source, out, publicKey), /published formal/);
  assert.throws(() => prepareStable({ ...release, tag_name: 'v1.0.1' }, base, source, out, publicKey), /does not match/);
  writeFileSync(join(source, 'MochiPrep_1.0.0_x64_en-US.msi'), 'changed');
  assert.throws(() => prepareStable(release, base, source, out, publicKey), /does not verify/);
});

test('Stable manifest updates cannot move backwards or republish the same release', () => {
  assert.equal(shouldPublish({ version: '0.10.0' }, { version: '0.9.0' }, 'stable'), false);
  assert.equal(shouldPublish({ version: '0.10.0' }, { version: '0.10.0' }, 'stable'), false);
  assert.equal(shouldPublish({ version: '0.10.0' }, { version: '1.0.0' }, 'stable'), true);
});

test('a bundle over the upload limit is published as parts that join back to the signed bytes', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'mochi-stable-parts-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const source = join(root, 'github');
  const out = join(root, 'public');
  mkdirSync(source);
  const key = generateKey();
  const publicKey = Buffer.from(publicKeyText(key.publicKey, key.keyId)).toString('base64');
  const large = Buffer.from('an AppImage larger than the limit');
  for (const { asset, kind } of updaterBundles('1.0.0')) {
    const bytes = kind === 'appimage' ? large : Buffer.from('small');
    writeFileSync(join(source, asset), bytes);
    writeFileSync(join(source, `${asset}.sig`),
      Buffer.from(sign(bytes, key, 'timestamp:1733097600\tversion:1.0.0')).toString('base64'));
  }
  writeFileSync(join(source, 'latest.json'), JSON.stringify({ version: '1.0.0', commit: 'a'.repeat(40) }));
  const release = { tag_name: 'v1.0.0', draft: false, prerelease: false, published_at: '2026-12-07T12:00:00Z' };
  const base = 'https://code.example.org/api/packages/owner/generic/mochiprep-stable';
  prepareStable(release, base, source, out, publicKey, { splitAbove: 10, partSize: 16 });
  const result = JSON.parse(readFileSync(join(out, 'latest.json')));
  const asset = 'MochiPrep_1.0.0_amd64.AppImage';
  const entry = result.platforms['linux-x86_64-appimage'];
  assert.deepEqual(entry.parts, [1, 2, 3].map((n) => ({
    url: `${base}/v1.0.0/${asset}.part${n}`, size: n < 3 ? 16 : large.length - 32,
  })));
  // The plugin's single URL is the first part, which fails its signature check on its own.
  assert.equal(entry.url, entry.parts[0].url);
  assert.deepEqual(result.platforms['linux-x86_64'], entry);
  assert.equal(existsSync(join(out, asset)), false);
  const joined = Buffer.concat([1, 2, 3].map((n) => readFileSync(join(out, `${asset}.part${n}`))));
  assert.deepEqual(joined, large);
  assert.equal(result.platforms['windows-x86_64-nsis'].parts, undefined);
  assert.equal(readFileSync(join(out, 'MochiPrep_1.0.0_x64-setup.exe'), 'utf8'), 'small');
});
