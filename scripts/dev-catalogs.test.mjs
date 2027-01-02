import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { pathToFileURL } from 'node:url';
import { BASE, IDS, WIN, world } from './dev-catalogs-fixture.mjs';
import { generateKey } from './minisign.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';

const every = (version) => Object.fromEntries(IDS.map((id) => [id, version]));
const [OLD, MID, NEW] = ['0.3.1-dev.58', '0.3.1-dev.59', '0.3.1-dev.60'];

test('a build that changed no plugin keeps every published entry and package', async (t) => {
  const { repo, publish, build } = world(t);
  const published = publish(repo.first, OLD);
  const { plugins, versions, lines, file } = await build(repo.commit({ 'README.md': 'changed' }), NEW);
  assert.deepEqual(versions, every(OLD));
  assert.equal(plugins[0].targets[WIN].url, `${BASE}/${OLD}-${repo.first}-r1/okx-${WIN}.mochiplugin`);
  for (const id of IDS) for (const target of KNOWN_TRIPLES) assert.ok(file(id, target).equals(published[id][target]));
  assert.ok(lines.includes(`::notice::The okx plugin stays at ${OLD}: nothing it is built from changed.`));
});

test('only the plugins that changed are new, and the report says why', async (t) => {
  const { repo, publish, build } = world(t);
  publish(repo.first, OLD);
  const commit = repo.commit({ 'crates/mochi-exchange-okx/src/lib.rs': '// changed', 'crates/mochi-integration-discord/src/lib.rs': '// changed' });
  const { plugins, versions, lines, packages, file } = await build(commit, NEW);
  assert.deepEqual(versions, { ...every(OLD), okx: NEW, discord: NEW });
  assert.equal(plugins[0].targets[WIN].url, `${BASE}/${NEW}-${commit}-r1/okx-${WIN}.mochiplugin`);
  assert.ok(file('okx').equals(packages.okx[WIN]));
  assert.ok(lines.includes(`::notice::The okx plugin is published at ${NEW}: crates/mochi-exchange-okx/src/lib.rs changed.`), lines.join('\n'));
});

test('a kept plugin is compared with the build it came from, not with the last one published', async (t) => {
  const { repo, publish, build } = world(t);
  publish(repo.first, OLD);
  // The second build publishes OKX and keeps the others, so the feed is a mix.
  const okxOnly = repo.commit({ 'crates/mochi-exchange-okx/src/lib.rs': '// changed' });
  (await build(okxOnly, MID)).publish();
  // Nothing changed since the second build, whose OKX is the published one.
  const { versions } = await build(repo.commit({ 'README.md': 'changed' }), NEW);
  assert.deepEqual(versions, { ...every(OLD), okx: MID });
});

test('a build that never reached the feed does not make its change look published', async (t) => {
  const { repo, publish, build } = world(t);
  publish(repo.first, OLD);
  const superseded = repo.commit({ 'crates/mochi-exchange-okx/src/lib.rs': '// changed' });
  assert.equal((await build(superseded, MID)).versions.okx, MID);
  const { versions } = await build(repo.commit({ 'README.md': 'changed' }), NEW);
  assert.deepEqual(versions, { ...every(OLD), okx: NEW });
});

test('the new build must be whole even where nothing of it is listed', async (t) => {
  const { repo, publish, build } = world(t);
  publish(repo.first, OLD);
  const commit = repo.commit({ 'README.md': 'changed' });
  await assert.rejects(build(commit, NEW, { broken: 'telegram' }), /telegram-.* is not a \.mochiplugin package/);
  await assert.rejects(build(commit, NEW, { secret: generateKey() }), /not signed by the official key/);
});

test('a shallow checkout, as in CI, fetches the published commit it lacks', async (t) => {
  const { repo, publish, build } = world(t);
  publish(repo.first, OLD);
  const commit = repo.commit({ 'crates/mochi-exchange-bybit/src/lib.rs': '// changed' });
  const parent = mkdtempSync(join(tmpdir(), 'shallow-'));
  t.after(() => rmSync(parent, { recursive: true, force: true }));
  const clone = join(parent, 'clone');
  execFileSync('git', ['clone', '--quiet', '--depth=1', '--branch=dev', pathToFileURL(repo.dir).href, clone]);
  assert.throws(() => execFileSync('git', ['-C', clone, 'cat-file', '-e', repo.first], { stdio: 'pipe' }));
  const { versions } = await build(commit, NEW, { repository: clone });
  assert.deepEqual(versions, { ...every(OLD), bybit: NEW });
});
