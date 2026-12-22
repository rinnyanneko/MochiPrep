import assert from 'node:assert/strict';
import { test } from 'node:test';
import { checkTag, workspaceVersion } from './check-version.mjs';
import { buildNotes } from './release-notes.mjs';
import { updaterBundles } from './updater-manifest.mjs';

test('the notes link each installer of that release, and nothing else', () => {
  const notes = buildNotes('v0.4.0');
  assert.match(notes, /^## Install\n/);
  assert.equal(notes.match(/^## /gm).length, 1);
  const links = [...notes.matchAll(/\]\((https:[^)]+\/releases\/download\/[^)]+)\)/g)].map((m) => m[1]);
  const base = 'https://github.com/rinnyanneko/MochiPrep/releases/download/v0.4.0/';
  assert.ok(links.every((link) => link.startsWith(base)), links.join('\n'));
  // The macOS updater archives are not for people: they download the .dmg.
  const updater = updaterBundles('0.4.0').filter((b) => b.kind !== 'app').map((b) => b.asset);
  assert.deepEqual(
    links.map((link) => link.slice(base.length)).sort(),
    [...updater, 'MochiPrep_0.4.0_x64.dmg', 'MochiPrep_0.4.0_aarch64.dmg', 'MochiPrep_0.4.0_amd64.deb', 'MochiPrep_0.4.0_arm64.deb', 'PKGBUILD'].sort(),
  );
  // Each system's row has its own processor's files.
  const row = (start) => notes.split('\n').find((l) => l.startsWith(start));
  assert.match(row('| Windows | ARM |'), /_arm64-setup\.exe\)/);
  assert.doesNotMatch(notes, /\.msi/);
  assert.match(row('| macOS | Intel |'), /_x64\.dmg\)/);
  assert.match(row('| Linux | ARM |'), /_arm64\.deb\).*_aarch64\.AppImage\)/);
});

test('the notes say that the installers are not code-signed, and where to read more', () => {
  const notes = buildNotes('v0.4.0');
  assert.match(notes, /blob\/v0\.4\.0\/README\.md#install\)/);
  assert.match(notes, /blob\/v0\.4\.0\/README\.md#unsigned-builds\)/);
  assert.match(notes, /not OS code-signed for now \(the updater artifacts are signed\)/);
});

test('a tag that is no release is refused', () => {
  for (const tag of ['v0.4.0-rc.1', '0.4.0', undefined]) assert.throws(() => buildNotes(tag), /is not vX\.Y\.Z/);
});

test('checkTag accepts the workspace version and refuses others', () => {
  const toml = '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "0.1.0"\nedition = "2021"\n';
  assert.equal(workspaceVersion(toml), '0.1.0');
  assert.equal(checkTag('v0.1.0', toml), null);
  assert.match(checkTag('v0.2.0', toml), /0\.1\.0/);
  assert.match(checkTag('0.1.0', toml), /v0\.1\.0/);
  assert.match(checkTag('v0.1.0', '[package]\nversion = "0.1.0"\n'), /workspace\.package/);
});

test('workspaceVersion tolerates spaces around the version line and ignores later sections', () => {
  const spaced = '[workspace.package]\r\n  version   =   "1.2.3"  \r\n[package]\nversion = "9.9.9"\n';
  assert.equal(workspaceVersion(spaced), '1.2.3');
  assert.equal(workspaceVersion('[workspace.package]\nedition = "2021"\n[package]\nversion = "9.9.9"\n'), null);
});
