import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { buildFolder, nextDevVersion, prepare, preparePlugins } from './dev-update.mjs';
import { generateKey, publicKeyText, sign } from './minisign.mjs';
import { buildPackage } from './plugin-package.mjs';
import { CATALOG_FILES, INTEGRATION_IDS, PLUGIN_IDS, buildCatalog, packageAssetName } from './plugins-catalog.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';

const version = '0.1.2-dev.42';
const commit = 'a'.repeat(40);
const bytes = 'MochiPrep signed updater fixture\n';
// Produced by Tauri CLI 2.12.4, using an ephemeral key and signer sign --app-version.
const publicKey = 'dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDBFQzNFMTYzQjMxMjhBNDIKUldSQ2loS3pZK0hERGdiNXU3V1dMeHlZVEtwWnFOQkJtWFh0QVl2SVY1R2V2MjFUVVdsSm85Y2IK';
const signature = 'dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVSQ2loS3pZK0hERHExSXNwTjV6ekR4UVVSV0c5RUhLYStEbkJHcldHdWdDeE1uN29veTVHcUFUeXQ5bTh4K0o2RzRLN3JYNHFoR1BmbWU3OEsyM2VYUjFOZkhHRVBibVFzPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk2MzE2Nzk2CWZpbGU6Zml4dHVyZS50eHQJdmVyc2lvbjowLjEuMi1kZXYuNDIKQzFpQ2FncHRrUkhrQjc1MHNKWkRYdHliQ2pxWjRCZ0Y3OUJkT0lwYSs5OWNYeWZUbUpQbnFPcnc3S0d0em5KMnBJMlloQlVmUEcwMnk0YXVrV3Z6QWc9PQo=';
const bundles = [
  ['x86_64-pc-windows-msvc', 'MochiPrep_0.1.2-dev.42_x64-setup.exe', 'MochiPrep_0.1.2-dev.42_x64_en-US.msi'],
  ['aarch64-pc-windows-msvc', 'MochiPrep_0.1.2-dev.42_arm64-setup.exe', 'MochiPrep_0.1.2-dev.42_arm64_en-US.msi'],
  ['x86_64-apple-darwin', 'MochiPrep.app.tar.gz'],
  ['aarch64-apple-darwin', 'MochiPrep.app.tar.gz'],
  ['x86_64-unknown-linux-gnu', 'MochiPrep_0.1.2-dev.42_amd64.AppImage'],
  ['aarch64-unknown-linux-gnu', 'MochiPrep_0.1.2-dev.42_aarch64.AppImage'],
];

test('Dev versions use the highest published Stable and stay above an existing feed', () => {
  const releases = [
    { tag_name: 'v0.3.9' }, { tag_name: 'v0.12.1' },
    { tag_name: 'v9.0.0', draft: true }, { tag_name: 'v8.0.0', prerelease: true },
  ];
  assert.equal(nextDevVersion(releases, '4'), '0.12.2-dev.4');
  assert.equal(nextDevVersion(releases, '4', { version: '1.0.1-dev.104' }), '1.0.1-dev.105');
  assert.equal(nextDevVersion(releases, '120', { version: '1.0.1-dev.104' }), '1.0.1-dev.120');
  assert.throws(() => nextDevVersion([releases[2]], '4'), /No published Stable/);
});

test('prepare finds all six target trees and refuses a wrong key or changed bundle', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'dev-artifacts-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  for (const [target, ...assets] of bundles) {
    const dir = join(root, `bundle-${target}`, 'nested');
    mkdirSync(dir, { recursive: true });
    for (const asset of assets) {
      writeFileSync(join(dir, asset), bytes);
      writeFileSync(join(dir, `${asset}.sig`), signature);
    }
  }
  const args = [version, commit, '1', 'https://updates.example.com', root];
  const out = join(root, 'publication');
  prepare(...args, out, publicKey);
  const manifest = JSON.parse(readFileSync(join(out, 'latest.json'), 'utf8'));
  assert.equal(manifest.commit, commit);
  assert.match(manifest.platforms['darwin-x86_64-app'].url, /MochiPrep_x64\.app\.tar\.gz$/);
  assert.match(manifest.platforms['darwin-aarch64-app'].url, /MochiPrep_aarch64\.app\.tar\.gz$/);
  assert.equal(readFileSync(join(out, 'MochiPrep_0.1.2-dev.42_arm64_en-US.msi'), 'utf8'), bytes);
  const wrong = generateKey();
  const wrongPublic = Buffer.from(publicKeyText(wrong.publicKey, wrong.keyId)).toString('base64');
  const wrongOut = join(root, 'wrong-key');
  assert.throws(() => prepare(...args, wrongOut, wrongPublic), /configured Dev updater key/);
  assert.equal(existsSync(join(wrongOut, 'latest.json')), false);
  const first = join(root, `bundle-${bundles[0][0]}`, 'nested', bundles[0][1]);
  writeFileSync(first, 'changed');
  assert.throws(() => prepare(...args, join(root, 'changed'), publicKey), /configured Dev updater key/);
  rmSync(first);
  assert.throws(() => prepare(...args, join(root, 'missing'), publicKey), /Expected one MochiPrep_/);
});

test('the plugins are published only with the signed catalogs of this very build', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'dev-plugins-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const key = generateKey();
  const officialKey = publicKeyText(key.publicKey, key.keyId);
  const encoded = Buffer.from(officialKey).toString('base64');
  const base = 'https://updates.example.com/packages';
  const ids = [...PLUGIN_IDS, ...INTEGRATION_IDS];
  const packages = Object.fromEntries(ids.map((id) => {
    const crate = INTEGRATION_IDS.includes(id) ? `mochi-integration-${id}` : `mochi-exchange-${id}`;
    const staticManifest = readFileSync(new URL(`../crates/${crate}/manifest.json`, import.meta.url), 'utf8');
    return [id, Object.fromEntries(KNOWN_TRIPLES.map((target) => [target, Buffer.from(buildPackage({
      exe: Buffer.from(`${id} ${target}`), staticManifest, target, devVersion: version, secret: key,
    }))]))];
  }));
  const dir = join(root, 'plugins');
  mkdirSync(dir);
  for (const id of ids) {
    for (const target of KNOWN_TRIPLES) writeFileSync(join(dir, packageAssetName(target, id)), packages[id][target]);
  }
  const writeCatalog = (kind, signer = key, of = commit) => {
    const baseUrl = buildFolder(version, of, '1', base);
    const catalog = buildCatalog({ kind, baseUrl, devVersion: version, packages, officialKey });
    writeFileSync(join(dir, CATALOG_FILES[kind]), catalog);
    writeFileSync(join(dir, `${CATALOG_FILES[kind]}.minisig`), sign(Buffer.from(catalog), signer, 'timestamp:1'));
  };
  const run = (name) => preparePlugins(version, commit, base.replace('.com', '.com:443'), dir, join(root, name), encoded);

  for (const kind of Object.keys(CATALOG_FILES)) writeCatalog(kind);
  run('good');
  const okx = JSON.parse(readFileSync(join(root, 'good', 'plugins.json'), 'utf8')).plugins[0];
  assert.equal(okx.version, version);
  assert.equal(okx.targets[KNOWN_TRIPLES[0]].url, `${base}/${version}-${commit}-r1/okx-${KNOWN_TRIPLES[0]}.mochiplugin`);
  assert.ok(existsSync(join(root, 'good', `binance-${KNOWN_TRIPLES[5]}.mochiplugin`)));
  const integrations = JSON.parse(readFileSync(join(root, 'good', 'integrations.json'), 'utf8')).plugins;
  assert.deepEqual(integrations.map((plugin) => [plugin.id, plugin.version]), [['discord', version], ['telegram', version]]);
  assert.ok(existsSync(join(root, 'good', `discord-${KNOWN_TRIPLES[5]}.mochiplugin`)));
  assert.ok(existsSync(join(root, 'good', `telegram-${KNOWN_TRIPLES[5]}.mochiplugin`)));

  // Neither catalog is published when the other one is wrong.
  for (const [kind, file] of Object.entries(CATALOG_FILES)) {
    const id = kind === 'integration' ? 'discord' : 'okx';
    const refused = (name, error) => {
      assert.throws(() => run(`${kind}-${name}`), error);
      assert.equal(existsSync(join(root, `${kind}-${name}`)), false);
    };
    writeCatalog(kind, generateKey());
    refused('wrong-key', new RegExp(`${file} does not verify`));
    writeCatalog(kind, key, 'b'.repeat(40));
    refused('other-commit', new RegExp(`${file} is not of this build`));
    writeCatalog(kind);
    const first = join(dir, packageAssetName(KNOWN_TRIPLES[0], id));
    writeFileSync(first, `${packages[id][KNOWN_TRIPLES[0]]} `);
    refused('changed', new RegExp(`${file} does not list these packages`));
    rmSync(first);
    refused('missing', new RegExp(`missing the ${id} package`));
    writeFileSync(first, packages[id][KNOWN_TRIPLES[0]]);
  }
});

const bash = process.platform === 'win32'
  ? join(process.env.ProgramFiles ?? 'C:/Program Files', 'Git/bin/bash.exe')
  : 'bash';

function publish(t, scenario, expectedStatus = 0) {
  if (process.platform === 'win32' && !existsSync(bash)) {
    t.skip('Requires Git Bash on Windows');
    return null;
  }
  const cwd = mkdtempSync(join(tmpdir(), 'publish-dev-'));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  copyFileSync(new URL('./publish-forgejo-update.sh', import.meta.url), join(cwd, 'publish.sh'));
  mkdirSync(join(cwd, 'publication'));
  writeFileSync(join(cwd, 'publication', 'artifact'), 'bundle');
  writeFileSync(join(cwd, 'publication', 'latest.json'), JSON.stringify({
    version: scenario === 'stable' ? '1.0.0' : version, commit,
  }));
  if (scenario !== 'stable' && scenario !== 'no-plugins') {
    mkdirSync(join(cwd, 'plugin-publication'));
    const names = ['plugins.json', 'plugins.json.minisig', 'integrations.json', 'integrations.json.minisig', 'plugin'];
    for (const name of names.filter((name) => scenario !== 'no-integrations' || !name.startsWith('integrations'))) writeFileSync(join(cwd, 'plugin-publication', name), 'bundle');
  }
  writeFileSync(join(cwd, 'previous.json'), JSON.stringify({
    version: scenario === 'stable' ? '0.10.0' : scenario === 'already-published' ? version : '0.1.2-dev.41',
    commit: scenario === 'already-published' ? commit : 'b'.repeat(40),
  }));
  writeFileSync(join(cwd, 'mocks.sh'), `
gh() {
  echo tip >> trace
  if [[ "$SCENARIO" = stable ]]; then
    echo "$STABLE_TAG"
  elif [[ "$SCENARIO" = obsolete || ( "$SCENARIO" = changed && $(grep -cx tip trace) -gt 1 ) ]]; then
    echo other
  else
    echo "$GITHUB_SHA"
  fi
}
node() {
  [[ "$1" = scripts/dev-update.mjs ]] || return 2
  shift
  command node "$DEV_UPDATE_SCRIPT" "$@"
}
git() {
  echo "git $*" >> trace
  if [[ "$1" = init ]]; then
    mkdir -p "$3/$CHANNEL"
    if [[ "$SCENARIO" = already-published || "$SCENARIO" = stable || -f live ]]; then
      cp previous.json "$3/$CHANNEL/latest.json"
    fi
  elif [[ "$3" = push && "$SCENARIO" = retry && ! -f live ]]; then
    touch live
    return 1
  fi
}
jq() {
  case "$*" in
    *plugins*) printf '%s/package-version-r1/plugin\\n' "$PACKAGE_BASE" ;;
    *) printf '%s/package-version-r2/artifact\\n' "$PACKAGE_BASE" ;;
  esac
}
curl() {
  case "$*" in
    *--upload-file*)
      echo "upload \${*: -1}" >> trace
      if [[ "$SCENARIO" = retry || "$SCENARIO" = different-bytes ]]; then printf 409; else printf 201; fi ;;
    *'--output existing'*)
      echo public-read >> trace
      if [[ "$SCENARIO" = different-bytes ]]; then printf wrong > existing; else printf bundle > existing; fi ;;
  esac
}
`);
  const result = spawnSync(bash, ['./publish.sh'], {
    cwd, encoding: 'utf8',
    env: { ...process.env, BASH_ENV: './mocks.sh', SCENARIO: scenario, VERSION: version,
      DEV_UPDATE_SCRIPT: fileURLToPath(new URL('./dev-update.mjs', import.meta.url)),
      BASE: 'https://code.mirukuneko.cc/api/v1/repos/mirukuneko/MochiPrep/raw/update-feed',
      PACKAGE_BASE: 'https://code.example.com/packages',
      CHANNEL: scenario === 'stable' ? 'stable' : 'dev', STABLE_TAG: 'v1.0.0', GH_TOKEN: 'test',
      FORGEJO_USERNAME: 'test', FORGEJO_PACKAGE_TOKEN: 'test',
      MOCHIPREP_DEV_UPDATER_PUBKEY: publicKey, GITHUB_REPOSITORY: 'test/project', GITHUB_SHA: commit, GITHUB_RUN_ATTEMPT: '2' },
  });
  assert.equal(result.status, expectedStatus, result.stderr || result.error?.message);
  return readFileSync(join(cwd, 'trace'), 'utf8');
}

test('a stale tip cannot publish before build verification or after upload', (t) => {
  const obsolete = publish(t, 'obsolete');
  if (obsolete === null) return;
  assert.equal(obsolete.trim(), 'tip');
  const changed = publish(t, 'changed');
  assert.match(changed, /upload/);
  assert.doesNotMatch(changed, / push /);
});

test('publishing compares immutable bytes and refreshes the feed after a push conflict', (t) => {
  const trace = publish(t, 'retry');
  if (trace === null) return;
  assert.match(trace, /public-read/);
  assert.match(trace, /git -C feed-1 push.*[\s\S]*git init .*feed-2[\s\S]*git -C feed-2 push/);
  assert.ok(trace.indexOf('public-read') < trace.indexOf(' push '));
  // The plugins are up before the feed names them, and the two advance together.
  // The plugins go where their catalog says, here the folder of an earlier attempt.
  assert.match(trace, /upload https:\/\/code\.example\.com\/packages\/package-version-r2\/artifact\n/);
  assert.match(trace, /upload https:\/\/code\.example\.com\/packages\/package-version-r1\/plugin\n/);
  assert.ok(trace.lastIndexOf('upload ') < trace.indexOf(' push '));
  assert.match(trace, /add -- dev\/plugins\.json dev\/plugins\.json\.minisig dev\/integrations\.json dev\/integrations\.json\.minisig/);
});

test('a Dev update without its plugins is not published', (t) => {
  if (process.platform === 'win32' && !existsSync(bash)) {
    t.skip('Requires Git Bash on Windows');
    return;
  }
  assert.throws(() => publish(t, 'no-plugins', 1), /trace/);
  assert.throws(() => publish(t, 'no-integrations', 1), /trace/);
});

test('Stable advances only its own manifest on the shared feed branch', (t) => {
  const trace = publish(t, 'stable');
  if (trace === null) return;
  assert.match(trace, /add -- stable\/latest\.json/);
  assert.doesNotMatch(trace, /add -- dev\//);
  assert.doesNotMatch(trace, /plugin/);
  assert.match(trace, /HEAD:refs\/heads\/update-feed/);
});

test('an already published candidate or conflicting immutable bytes leave the pointer alone', (t) => {
  const published = publish(t, 'already-published');
  if (published === null) return;
  assert.doesNotMatch(published, /upload/);
  const conflict = publish(t, 'different-bytes', 1);
  assert.match(conflict, /public-read/);
  assert.doesNotMatch(conflict, / push /);
});
