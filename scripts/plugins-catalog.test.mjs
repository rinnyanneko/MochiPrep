import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { generateKey, publicKeyText, sign } from './minisign.mjs';
import { buildPackage, signedManifestText } from './plugin-package.mjs';
import { buildCatalog, catalogSignature, packageAssetName, packageUrl } from './plugins-catalog.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';

const okxManifest = readFileSync(fileURLToPath(new URL('../crates/mochi-exchange-okx/manifest.json', import.meta.url)), 'utf8');
const bybitManifest = readFileSync(fileURLToPath(new URL('../crates/mochi-exchange-bybit/manifest.json', import.meta.url)), 'utf8');
const binanceManifest = readFileSync(fileURLToPath(new URL('../crates/mochi-exchange-binance/manifest.json', import.meta.url)), 'utf8');
const discordManifest = readFileSync(fileURLToPath(new URL('../crates/mochi-integration-discord/manifest.json', import.meta.url)), 'utf8');
const telegramManifest = readFileSync(fileURLToPath(new URL('../crates/mochi-integration-telegram/manifest.json', import.meta.url)), 'utf8');
const TAG = 'v0.1.1';

/** A package for `target` signed as tauri signer would, by `key`, standing in for the updater key. */
function officialPackage(key, target, staticManifest = okxManifest) {
  const exe = Buffer.from(`plugin for ${target} ${JSON.parse(staticManifest).id}`);
  const manifest = signedManifestText(staticManifest, exe, target);
  const tauriSig = Buffer.from(sign(Buffer.from(manifest), key, 'timestamp:1764288000\tfile:manifest.json')).toString('base64');
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  return Buffer.from(buildPackage({ exe, staticManifest, target, tauriSig, officialKey }));
}

function discordPackages(key) {
  return Object.fromEntries(KNOWN_TRIPLES.map((target) => [target, officialPackage(key, target, discordManifest)]));
}

function telegramPackages(key) {
  return Object.fromEntries(KNOWN_TRIPLES.map((target) => [target, officialPackage(key, target, telegramManifest)]));
}

function allPackages(key) {
  const of = (manifest) => Object.fromEntries(KNOWN_TRIPLES.map((target) => [target, officialPackage(key, target, manifest)]));
  return { okx: of(okxManifest), bybit: of(bybitManifest), binance: of(binanceManifest) };
}

const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');

test('every target is listed with its versioned URL and sha256', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const packages = allPackages(key);
  const catalog = JSON.parse(buildCatalog({ tag: TAG, packages, officialKey }));
  const manifest = JSON.parse(okxManifest);
  assert.equal(catalog.format, 1);
  assert.equal(catalog.plugins.length, 3);
  const [okx, bybit, binance] = catalog.plugins;
  const bybitStatic = JSON.parse(bybitManifest);
  const binanceStatic = JSON.parse(binanceManifest);
  assert.deepEqual(
    { id: binance.id, name: binance.name, version: binance.version, protocol_version: binance.protocol_version },
    { id: 'binance', name: binanceStatic.name, version: binanceStatic.version, protocol_version: binanceStatic.protocol_version },
  );
  assert.deepEqual(Object.keys(binance.targets).sort(), [...KNOWN_TRIPLES].sort());
  assert.deepEqual(
    { id: bybit.id, name: bybit.name, version: bybit.version, protocol_version: bybit.protocol_version },
    { id: 'bybit', name: bybitStatic.name, version: bybitStatic.version, protocol_version: bybitStatic.protocol_version },
  );
  assert.deepEqual(Object.keys(bybit.targets).sort(), [...KNOWN_TRIPLES].sort());
  assert.deepEqual(
    { id: okx.id, name: okx.name, version: okx.version, protocol_version: okx.protocol_version },
    { id: 'okx', name: manifest.name, version: manifest.version, protocol_version: manifest.protocol_version },
  );
  assert.deepEqual(Object.keys(okx.targets).sort(), [...KNOWN_TRIPLES].sort());
  for (const target of KNOWN_TRIPLES) {
    assert.deepEqual(okx.targets[target], {
      url: `https://github.com/rinnyanneko/MochiPrep/releases/download/${TAG}/okx-${target}.mochiplugin`,
      sha256: sha256(packages.okx[target]),
    });
    assert.deepEqual(bybit.targets[target], {
      url: `https://github.com/rinnyanneko/MochiPrep/releases/download/${TAG}/bybit-${target}.mochiplugin`,
      sha256: sha256(packages.bybit[target]),
    });
    assert.deepEqual(binance.targets[target], {
      url: `https://github.com/rinnyanneko/MochiPrep/releases/download/${TAG}/binance-${target}.mochiplugin`,
      sha256: sha256(packages.binance[target]),
    });
    assert.equal(packageUrl(TAG, target, 'binance'), binance.targets[target].url);
    assert.equal(packageAssetName(target, 'binance'), `binance-${target}.mochiplugin`);
    assert.equal(packageUrl(TAG, target, 'bybit'), bybit.targets[target].url);
    assert.equal(packageAssetName(target, 'bybit'), `bybit-${target}.mochiplugin`);
    assert.equal(packageUrl(TAG, target), okx.targets[target].url);
    assert.equal(packageAssetName(target), `okx-${target}.mochiplugin`);
  }
});

test('a missing target fails', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const packages = allPackages(key);
  delete packages.okx['aarch64-apple-darwin'];
  assert.throws(() => buildCatalog({ tag: TAG, packages, officialKey }), /okx package for aarch64-apple-darwin/);
  const noBybit = allPackages(key);
  delete noBybit.bybit['aarch64-apple-darwin'];
  assert.throws(() => buildCatalog({ tag: TAG, packages: noBybit, officialKey }), /bybit package for aarch64-apple-darwin/);
  assert.throws(() => buildCatalog({ tag: TAG, packages: { okx: allPackages(key).okx }, officialKey }), /missing the bybit package/);
  const noBinance = allPackages(key);
  delete noBinance.binance;
  assert.throws(() => buildCatalog({ tag: TAG, packages: noBinance, officialKey }), /missing the binance package/);
});

test('a package not signed by the official key, or built for another target, fails', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const other = generateKey();
  const win = 'x86_64-pc-windows-msvc';
  const unofficial = allPackages(key);
  unofficial.bybit[win] = officialPackage(other, win, bybitManifest);
  assert.throws(() => buildCatalog({ tag: TAG, packages: unofficial, officialKey }), /bybit-x86_64-pc-windows-msvc.*official key/);
  const swapped = allPackages(key);
  swapped.okx[win] = officialPackage(key, 'aarch64-pc-windows-msvc');
  assert.throws(() => buildCatalog({ tag: TAG, packages: swapped, officialKey }), /built for aarch64-pc-windows-msvc/);
  // A Bybit package under OKX's name is not another plugin's to list.
  const crossed = allPackages(key);
  crossed.okx[win] = officialPackage(key, win, bybitManifest);
  assert.throws(() => buildCatalog({ tag: TAG, packages: crossed, officialKey }), /okx-x86_64-pc-windows-msvc.*bybit plugin/);
  const crossedBinance = allPackages(key);
  crossedBinance.binance[win] = officialPackage(key, win, bybitManifest);
  assert.throws(() => buildCatalog({ tag: TAG, packages: crossedBinance, officialKey }), /binance-x86_64-pc-windows-msvc.*bybit plugin/);
});

test('a Dev catalog takes only packages of its version, from an HTTPS folder', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const dev = { packages: allPackages(key), officialKey, devVersion: '0.2.2-dev.31', baseUrl: 'https://feed.example/a/' };
  // These carry the workspace's version.
  assert.throws(() => buildCatalog(dev), /is not version 0\.2\.2-dev\.31/);
  assert.throws(() => buildCatalog({ ...dev, baseUrl: 'http://feed.example/a' }), /HTTPS/);
  assert.throws(() => buildCatalog({ ...dev, devVersion: '0.2.2' }), /expected a Dev version/);
});

test('a Dev catalog lists a kept plugin at its own version and address, beside the new ones', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const at = (staticManifest, devVersion) => Object.fromEntries(KNOWN_TRIPLES.map((target) => [target, Buffer.from(buildPackage({
    exe: Buffer.from(target), staticManifest, target, devVersion, secret: key,
  }))]));
  const packages = { okx: at(okxManifest, '0.2.2-dev.29'), bybit: at(bybitManifest, '0.2.2-dev.31'), binance: at(binanceManifest, '0.2.2-dev.31') };
  const dev = { packages, officialKey, devVersion: '0.2.2-dev.31', baseUrl: 'https://feed.example/new' };
  const okx = { version: '0.2.2-dev.29', baseUrl: 'https://feed.example/old' };
  const { plugins } = JSON.parse(buildCatalog({ ...dev, kept: { okx } }));
  const win = 'x86_64-pc-windows-msvc';
  assert.deepEqual(plugins.map(({ id, version, targets }) => [id, version, targets[win].url]), [
    ['okx', '0.2.2-dev.29', `https://feed.example/old/okx-${win}.mochiplugin`],
    ['bybit', '0.2.2-dev.31', `https://feed.example/new/bybit-${win}.mochiplugin`],
    ['binance', '0.2.2-dev.31', `https://feed.example/new/binance-${win}.mochiplugin`],
  ]);
  assert.equal(plugins[0].targets[win].sha256, sha256(packages.okx[win]));
  assert.throws(() => buildCatalog(dev), /okx-.* is not version 0\.2\.2-dev\.31/);
  assert.throws(() => buildCatalog({ ...dev, kept: { okx, bybit: okx } }), /bybit-.* is not version 0\.2\.2-dev\.29/);
  // A release lists what its own tag built.
  assert.throws(() => buildCatalog({ tag: TAG, packages, officialKey, kept: { okx } }), /only a Dev catalog/);
});

test('a tag that is not vX.Y.Z fails', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  assert.throws(() => buildCatalog({ tag: 'latest', packages: allPackages(key), officialKey }), /vX\.Y\.Z/);
});

test('the integration catalog lists discord and telegram, and the exchange catalog neither', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const packages = { ...allPackages(key), discord: discordPackages(key), telegram: telegramPackages(key) };
  const ids = (kind) => JSON.parse(buildCatalog({ kind, tag: TAG, packages, officialKey })).plugins.map((plugin) => plugin.id);
  assert.deepEqual(ids('integration'), ['discord', 'telegram']);
  assert.deepEqual(ids('exchange'), ['okx', 'bybit', 'binance']);
  assert.deepEqual(ids(undefined), ['okx', 'bybit', 'binance']);
  assert.throws(() => ids('other'), /--kind must be/);
  const listed = JSON.parse(buildCatalog({ kind: 'integration', tag: TAG, packages, officialKey })).plugins;
  for (const plugin of listed) {
    for (const target of KNOWN_TRIPLES) {
      assert.deepEqual(plugin.targets[target], {
        url: `https://github.com/rinnyanneko/MochiPrep/releases/download/${TAG}/${plugin.id}-${target}.mochiplugin`,
        sha256: sha256(packages[plugin.id][target]),
      });
    }
  }
});

test('a package of the other kind is refused', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const win = 'x86_64-pc-windows-msvc';
  const packages = { ...allPackages(key), discord: discordPackages(key), telegram: telegramPackages(key) };
  // The same id does not make it the same kind.
  packages.discord[win] = officialPackage(key, win, okxManifest.replace('"okx"', '"discord"'));
  packages.okx[win] = officialPackage(key, win, discordManifest.replace('"discord"', '"okx"'));
  assert.throws(() => buildCatalog({ kind: 'integration', tag: TAG, packages, officialKey }), /discord-x86_64-pc-windows-msvc.*is an exchange plugin/);
  assert.throws(() => buildCatalog({ tag: TAG, packages, officialKey }), /okx-x86_64-pc-windows-msvc.*is an integration plugin/);
});

test('an incomplete set of integration targets is refused', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const discord = discordPackages(key);
  const telegram = telegramPackages(key);
  delete telegram['aarch64-apple-darwin'];
  assert.throws(() => buildCatalog({ kind: 'integration', tag: TAG, packages: { discord, telegram }, officialKey }), /telegram package for aarch64-apple-darwin/);
});

test('the catalog signature is the decoded Tauri signature, checked against the official key', () => {
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const catalog = Buffer.from(buildCatalog({ tag: TAG, packages: allPackages(key), officialKey }));
  const minisig = sign(catalog, key, 'timestamp:1764288000\tfile:plugins.json');
  const tauriSig = `${Buffer.from(minisig).toString('base64')}\n`;
  assert.equal(catalogSignature(catalog, tauriSig, officialKey), minisig);
  const other = generateKey();
  const foreign = Buffer.from(sign(catalog, other, 'timestamp:1\tfile:plugins.json')).toString('base64');
  assert.throws(() => catalogSignature(catalog, foreign, officialKey), /does not verify/);
  assert.throws(() => catalogSignature(Buffer.from('{}'), tauriSig, officialKey), /does not verify/);
});

test('a --packages outside the allowed places is reported as such, not as missing packages', () => {
  const script = fileURLToPath(new URL('./plugins-catalog.mjs', import.meta.url));
  const out = path.join(mkdtempSync(path.join(tmpdir(), 'plugins-catalog-')), 'plugins.json');
  const outside = path.resolve('/mochiprep-outside-every-root');
  assert.throws(
    () => execFileSync(process.execPath, [script, '--tag', TAG, '--packages', outside, '--out', out], { stdio: 'pipe', encoding: 'utf8' }),
    (error) => error.status === 1 && /--packages must be inside/.test(error.stderr) && !/missing/.test(error.stderr),
  );
});
