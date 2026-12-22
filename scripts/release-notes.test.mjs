import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { checkTag, workspaceVersion } from './check-version.mjs';
import { buildNotes, readReports } from './release-notes.mjs';
import { updaterBundles } from './updater-manifest.mjs';

const win = { target: 'win32-x64', metric: 'workingSet', bytes: 19327352, mib: 18.4, liveFeed: 'connected', idleSeconds: 12, measuredAt: '2026-11-16T00:00:00Z', commit: 'abc1234' };
const mac = { target: 'darwin-arm64', metric: 'footprint', bytes: 25165824, mib: 24, liveFeed: 'degraded', idleSeconds: 12, measuredAt: '2026-11-16T00:00:00Z', commit: 'abc1234' };

test('notes have a memory table row per target, sorted, with the method and caveats', () => {
  const notes = buildNotes([mac, win]);
  assert.match(notes, /^## Memory/m);
  assert.match(notes, /^\| Target \| Metric \| Backend MiB \| Plugin processes MiB \| Total MiB \| Live feed \|$/m);
  const rows = notes.split('\n').filter((l) => l.startsWith('| ') && !l.includes('---') && !l.startsWith('| Target'));
  assert.equal(rows.length, 2);
  // Reports from before plugins: the backend alone, which is also the total.
  assert.equal(rows[0], '| darwin-arm64 | footprint | 24 | none | 24 | degraded |');
  assert.equal(rows[1], '| win32-x64 | workingSet | 18.4 | none | 18.4 | connected |');
  assert.ok(
    notes.includes('through the OKX plugin, which runs as its own process. Targets are `<platform>-<arch>` as Node names them'),
  );
  assert.match(notes, /interface closed/);
  assert.match(notes, /12 s/);
  assert.match(notes, /83 MiB/);
  assert.match(notes, /bd11fbe/);
  assert.match(notes, /the backend gate is 32 MiB and the plugin gate is 20 MiB for each plugin process/);
  assert.match(notes, /total is reported, not gated/);
  assert.match(notes, /gates are checked on Windows x86_64 before a release; CI numbers are for reference/);
  assert.match(notes, /`win32-x64` is Windows x86_64/);
  assert.doesNotMatch(notes, /is gated/);
  assert.match(notes, /without a connected feed are not comparable/);
});

test('a row shows the backend, each plugin process and the total', () => {
  const withPlugin = {
    ...win,
    mib: 15.64,
    backend: { bytes: 16400000, mib: 15.64 },
    plugins: [{ name: 'plugin', bytes: 18330000, mib: 17.48 }],
    total: { bytes: 34730000, mib: 33.12 },
  };
  const row = buildNotes([withPlugin]).split('\n').find((l) => l.startsWith('| win32-x64'));
  assert.equal(row, '| win32-x64 | workingSet | 15.64 | plugin 17.48 | 33.12 | connected |');
  const two = { ...withPlugin, plugins: [...withPlugin.plugins, { name: 'other', bytes: 1, mib: 2 }] };
  assert.match(buildNotes([two]), /\| plugin 17\.48, other 2 \|/);
});

test('notes have Install and exchange sections', () => {
  const notes = buildNotes([win]);
  assert.match(notes, /^## Install/m);
  assert.match(notes, /README\.md#install/);
  assert.match(notes, /README\.md#unsigned-builds/);
  assert.match(notes, /not OS code-signed for now \(the updater artifacts are signed\)/);
  assert.doesNotMatch(notes, /are unsigned/);
  assert.match(notes, /^## OKX, Bybit and Binance/m);
  assert.match(notes, /simulated exchanges/);
  assert.match(notes, /tried OKX on a real account/);
  assert.match(notes, /not.*OKX Demo Trading/i);
  assert.match(notes, /Bybit Demo Trading/);
  assert.match(notes, /Binance Demo/);
  assert.match(notes, /Bybit and Binance have only ever run against a simulated exchange/);
});

test('a tag\'s notes begin with a link to each installer of that release', () => {
  const notes = buildNotes([win], 'v0.4.0');
  assert.match(notes, /^## Download\n/);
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
  assert.match(row('| Windows | ARM |'), /_arm64-setup\.exe\).*_arm64_en-US\.msi\)/);
  assert.match(row('| macOS | Intel |'), /_x64\.dmg\)/);
  assert.match(row('| Linux | ARM |'), /_arm64\.deb\).*_aarch64\.AppImage\)/);
});

test('notes made without a tag link no download, and a tag that is no release is refused', () => {
  assert.doesNotMatch(buildNotes([win]), /## Download|releases\/download/);
  assert.throws(() => buildNotes([win], 'v0.4.0-rc.1'), /is not vX\.Y\.Z/);
});

test('no reports still yields a notes file that says so', () => {
  assert.match(buildNotes([]), /No memory reports/);
});

test('readReports finds memory-*.json recursively and skips others', () => {
  const dir = mkdtempSync(join(tmpdir(), 'notes-'));
  try {
    mkdirSync(join(dir, 'memory-a'));
    writeFileSync(join(dir, 'memory-a', 'memory-a.json'), JSON.stringify(win));
    writeFileSync(join(dir, 'other.json'), '{}');
    assert.deepEqual(readReports(dir), [win]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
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
