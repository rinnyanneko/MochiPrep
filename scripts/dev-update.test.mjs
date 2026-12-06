import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { nextDevVersion, prepare } from './dev-update.mjs';
import { generateKey, publicKeyText } from './minisign.mjs';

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
  copyFileSync(new URL('./publish-dev-update.sh', import.meta.url), join(cwd, 'publish.sh'));
  writeFileSync(join(cwd, 'mocks.sh'), `
gh() {
  echo tip >> trace
  if [[ "$SCENARIO" = obsolete || ( "$SCENARIO" = changed && $(grep -cx tip trace) -gt 1 ) ]]; then
    echo other
  else
    echo "$GITHUB_SHA"
  fi
}
node() {
  if [[ "$2" = prepare ]]; then
    mkdir publication
    printf bundle > publication/artifact
    printf '{}\\n' > publication/latest.json
  elif [[ "$SCENARIO" = already-published ]]; then
    return 3
  fi
}
aws() {
  echo "$*" >> trace
  case "$2" in
    list-objects-v2) if [[ -f live || "$SCENARIO" = already-published ]]; then echo dev/latest.json; else echo None; fi ;;
    get-object)
      if [[ "$*" = *prior.json* ]]; then printf '{}\\n' > prior.json; echo etag
      elif [[ "$SCENARIO" = different-bytes ]]; then printf wrong > existing
      else printf bundle > existing; fi ;;
    put-object)
      if [[ "$*" = *"--key dev/latest.json"* ]]; then
        if [[ "$SCENARIO" = retry && ! -f live ]]; then touch live; return 1; fi
      elif [[ "$SCENARIO" = retry || "$SCENARIO" = different-bytes ]]; then return 1
      fi ;;
  esac
}
curl() { echo "read $*" >> trace; }
`);
  const result = spawnSync(bash, ['./publish.sh'], {
    cwd, encoding: 'utf8',
    env: { ...process.env, BASH_ENV: './mocks.sh', SCENARIO: scenario, VERSION: version,
      BASE: 'https://updates.example.com', BUCKET: 'test', AWS_ENDPOINT_URL: 'https://s3.example.com',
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
  assert.match(changed, /put-object .*\/2\/artifact .*--if-none-match \*/);
  assert.doesNotMatch(changed, /put-object .*--key dev\/latest\.json/);
});

test('publishing compares immutable bytes and refreshes the ETag on a pointer conflict', (t) => {
  const trace = publish(t, 'retry');
  if (trace === null) return;
  assert.match(trace, /get-object .*\/2\/artifact.*existing/);
  const pointer = trace.split('\n').filter((line) => line.includes('put-object') && line.includes('--key dev/latest.json'));
  assert.equal(pointer.length, 2);
  assert.match(pointer[0], /--if-none-match \*/);
  assert.match(pointer[1], /--if-match etag/);
  assert.ok(trace.indexOf('read ') < trace.indexOf(pointer[0]));
});

test('an already published candidate or conflicting immutable bytes leave the pointer alone', (t) => {
  const published = publish(t, 'already-published');
  if (published === null) return;
  assert.doesNotMatch(published, /put-object /);
  const conflict = publish(t, 'different-bytes', 1);
  assert.match(conflict, /get-object .*existing/);
  assert.doesNotMatch(conflict, /put-object .*--key dev\/latest\.json/);
});
