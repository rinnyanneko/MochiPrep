import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { generateKey, publicKeyText, secretKeyText, sign, verify } from './minisign.mjs';
import { workspaceVersion } from './check-version.mjs';
import { buildPackage, resignPackage, signedManifestText, versionProblem } from './plugin-package.mjs';

const script = fileURLToPath(new URL('./plugin-package.mjs', import.meta.url));
const okxManifest = fileURLToPath(new URL('../crates/mochi-exchange-okx/manifest.json', import.meta.url));
const TARGET = 'x86_64-unknown-linux-gnu';

function tempDir(t) {
  const dir = mkdtempSync(join(tmpdir(), 'plugin-package-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test('the package sha256 field matches the executable', (t) => {
  const dir = tempDir(t);
  const exe = Buffer.from('#!/bin/sh\necho plugin\n');
  const exePath = join(dir, 'plugin');
  writeFileSync(exePath, exe);
  const key = generateKey();
  writeFileSync(join(dir, 'key.sec'), secretKeyText(key));
  const out = join(dir, 'okx.mochiplugin');
  const run = spawnSync(
    process.execPath,
    [script, '--exe', exePath, '--manifest', okxManifest, '--target', TARGET, '--out', out, '--sign-key', join(dir, 'key.sec')],
    { encoding: 'utf8' },
  );
  assert.equal(run.status, 0, run.stderr);

  const pkg = JSON.parse(readFileSync(out, 'utf8'));
  assert.deepEqual(Object.keys(pkg), ['format', 'manifest', 'signature', 'publisher_key', 'executable']);
  assert.equal(pkg.format, 1);
  const manifest = JSON.parse(pkg.manifest);
  assert.equal(manifest.executable_sha256, createHash('sha256').update(exe).digest('hex'));
  assert.equal(manifest.target, TARGET);
  assert.equal(manifest.id, 'okx');
  assert.deepEqual(Buffer.from(pkg.executable, 'base64'), exe);
  assert.equal(pkg.publisher_key, publicKeyText(key.publicKey, key.keyId));
  assert.ok(verify(Buffer.from(pkg.manifest), pkg.signature, pkg.publisher_key));
});

test('a Tauri signature of the manifest is decoded into the package', () => {
  const exe = Buffer.from([0x4d, 0x5a, 0x90, 0x00]);
  const staticManifest = readFileSync(okxManifest, 'utf8');
  const manifestText = signedManifestText(staticManifest, exe, TARGET);
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  // `tauri signer sign` writes base64 of the minisign signature text.
  const tauriSig = Buffer.from(sign(Buffer.from(manifestText), key, 'timestamp:1764288000\tfile:manifest.json')).toString('base64');

  const pkg = JSON.parse(buildPackage({ exe, staticManifest, target: TARGET, tauriSig, officialKey }));
  assert.equal(pkg.manifest, manifestText);
  assert.equal(pkg.publisher_key, officialKey);
  assert.ok(verify(Buffer.from(pkg.manifest), pkg.signature, officialKey));

  const other = generateKey();
  const wrongSig = Buffer.from(sign(Buffer.from(manifestText), other, 'x')).toString('base64');
  assert.throws(
    () => buildPackage({ exe, staticManifest, target: TARGET, tauriSig: wrongSig, officialKey }),
    /does not verify/,
  );
});

test('an integration manifest keeps its kind and scopes', () => {
  const integration = { kind: 'integration', id: 'acme', version: '1.0.0', protocol_version: 1, config_fields: [], domains: [], scopes: ['notify'] };
  const { executable_sha256, target, ...rest } = JSON.parse(signedManifestText(JSON.stringify(integration), Buffer.from('exe'), TARGET));
  assert.deepEqual(rest, integration);
  assert.equal(target, TARGET);
  assert.match(executable_sha256, /^[0-9a-f]{64}$/);
});

test('a manifest that already names a hash or target is refused', () => {
  const staticManifest = JSON.stringify({ id: 'okx', target: TARGET });
  assert.throws(() => signedManifestText(staticManifest, Buffer.from('x'), TARGET), /already/);
});

test('--write-manifest refuses packing options', (t) => {
  const dir = tempDir(t);
  const exePath = join(dir, 'plugin');
  writeFileSync(exePath, Buffer.from('x'));
  writeFileSync(join(dir, 'key.sec'), secretKeyText(generateKey()));
  const base = [script, '--exe', exePath, '--manifest', okxManifest, '--target', TARGET, '--write-manifest', join(dir, 'm.json')];
  for (const extra of [
    ['--out', join(dir, 'p.mochiplugin')],
    ['--sign-key', join(dir, 'key.sec')],
    ['--tauri-sig', join(dir, 'x.sig')],
  ]) {
    const run = spawnSync(process.execPath, [...base, ...extra], { encoding: 'utf8' });
    assert.equal(run.status, 1, extra[0]);
    assert.match(run.stderr, /--write-manifest only writes the manifest to sign/);
  }
  const run = spawnSync(process.execPath, base, { encoding: 'utf8' });
  assert.equal(run.status, 0, run.stderr);
  assert.equal(readFileSync(join(dir, 'm.json'), 'utf8'), signedManifestText(readFileSync(okxManifest, 'utf8'), Buffer.from('x'), TARGET));
});

test('--unsigned writes a package with no signature, and resignPackage signs it with a new key', (t) => {
  const dir = tempDir(t);
  const exe = Buffer.from('#!/bin/sh\necho plugin\n');
  const exePath = join(dir, 'plugin');
  writeFileSync(exePath, exe);
  const out = join(dir, 'okx.mochiplugin');
  const run = spawnSync(
    process.execPath,
    [script, '--exe', exePath, '--manifest', okxManifest, '--target', TARGET, '--out', out, '--unsigned'],
    { encoding: 'utf8' },
  );
  assert.equal(run.status, 0, run.stderr);
  const unsigned = JSON.parse(readFileSync(out, 'utf8'));
  assert.deepEqual(Object.keys(unsigned), ['format', 'manifest', 'signature', 'publisher_key', 'executable']);
  assert.equal(unsigned.signature, '');
  assert.equal(unsigned.publisher_key, '');
  assert.equal(unsigned.manifest, signedManifestText(readFileSync(okxManifest, 'utf8'), exe, TARGET));

  const key = generateKey();
  const resigned = JSON.parse(resignPackage(readFileSync(out, 'utf8'), key));
  assert.equal(resigned.manifest, unsigned.manifest);
  assert.equal(resigned.executable, unsigned.executable);
  assert.equal(resigned.publisher_key, publicKeyText(key.publicKey, key.keyId));
  assert.ok(verify(Buffer.from(resigned.manifest), resigned.signature, resigned.publisher_key));

  const both = spawnSync(
    process.execPath,
    [script, '--exe', exePath, '--manifest', okxManifest, '--target', TARGET, '--out', out, '--unsigned', '--sign-key', exePath],
    { encoding: 'utf8' },
  );
  assert.equal(both.status, 1);
  assert.match(both.stderr, /exactly one of --sign-key, --tauri-sig and --unsigned/);
});

test('a Dev build is packed at its Dev version and checked against the Dev key', (t) => {
  const dir = tempDir(t);
  const exePath = join(dir, 'plugin');
  writeFileSync(exePath, Buffer.from('x'));
  const key = generateKey();
  const env = { ...process.env, MOCHIPREP_DEV_UPDATER_PUBKEY: Buffer.from(publicKeyText(key.publicKey, key.keyId)).toString('base64') };
  const run = (args, runEnv = env) => spawnSync(process.execPath,
    [script, '--exe', exePath, '--manifest', okxManifest, '--target', TARGET, ...args], { encoding: 'utf8', env: runEnv });
  const dev = ['--dev-version', '0.2.2-dev.31'];
  const text = join(dir, 'okx.json');
  assert.equal(run([...dev, '--write-manifest', text]).status, 0);
  assert.equal(JSON.parse(readFileSync(text, 'utf8')).version, '0.2.2-dev.31');

  const sig = join(dir, 'okx.json.sig');
  writeFileSync(sig, Buffer.from(sign(readFileSync(text), key, 'timestamp:1')).toString('base64'));
  const out = join(dir, 'okx.mochiplugin');
  const packed = run([...dev, '--tauri-sig', sig, '--out', out]);
  assert.equal(packed.status, 0, packed.stderr);
  assert.equal(JSON.parse(readFileSync(out, 'utf8')).publisher_key, publicKeyText(key.publicKey, key.keyId));
  // The release key is not asked about a Dev package, nor the Dev key about a release.
  assert.match(run(['--tauri-sig', sig, '--out', out]).stderr, /does not verify/);
  assert.match(run([...dev, '--tauri-sig', sig, '--out', out], { ...env, MOCHIPREP_DEV_UPDATER_PUBKEY: '' }).stderr, /PUBKEY is not set/);
  assert.match(run(['--dev-version', '0.2.2', '--write-manifest', text]).stderr, /expected a Dev version/);
});

test('the OKX manifest carries the workspace version', () => {
  const version = workspaceVersion(readFileSync(new URL('../Cargo.toml', import.meta.url), 'utf8'));
  assert.ok(version);
  assert.equal(JSON.parse(readFileSync(okxManifest, 'utf8')).version, version);
  assert.equal(versionProblem(readFileSync(okxManifest, 'utf8'), version), null);
});

test('a manifest whose version is not the workspace version is refused', (t) => {
  const manifest = JSON.parse(readFileSync(okxManifest, 'utf8'));
  manifest.version = '0.0.0-other';
  assert.equal(
    versionProblem(JSON.stringify(manifest), '1.2.3'),
    'the manifest\'s version is not the workspace version "1.2.3" ([workspace.package] in Cargo.toml); set the manifest\'s version to match',
  );

  const dir = tempDir(t);
  const exePath = join(dir, 'plugin');
  writeFileSync(exePath, Buffer.from('x'));
  writeFileSync(join(dir, 'manifest.json'), JSON.stringify(manifest));
  const run = spawnSync(
    process.execPath,
    [script, '--exe', exePath, '--manifest', join(dir, 'manifest.json'), '--target', TARGET, '--out', join(dir, 'p.mochiplugin'), '--unsigned'],
    { encoding: 'utf8' },
  );
  assert.equal(run.status, 1);
  assert.match(run.stderr, /plugin-package: the manifest's version is not the workspace version/);
});
