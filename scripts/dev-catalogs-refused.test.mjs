// Apart from dev-catalogs.test.mjs, so the two run at the same time: git makes both slow on Windows.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { fetchPackage } from './dev-catalogs.mjs';
import { IDS, world } from './dev-catalogs-fixture.mjs';
import { generateKey } from './minisign.mjs';
import { KNOWN_TRIPLES } from './triples.mjs';

const every = (version) => Object.fromEntries(IDS.map((id) => [id, version]));
const [OLD, NEW] = ['0.3.1-dev.58', '0.3.1-dev.60'];

test('a published entry that cannot be trusted or followed is not kept', async (t) => {
  const { repo, feed, served, publish, build } = world(t);
  const commit = repo.commit({ 'README.md': 'changed' });
  const isNew = async (why, options) => {
    const { versions, lines } = await build(commit, NEW, options);
    assert.deepEqual(versions, every(NEW), String(why));
    const warned = lines.filter((line) => line.startsWith('::warning::The okx plugin is published'));
    assert.equal(warned.length, 1, lines.join('\n'));
    assert.match(warned[0], why);
  };
  await isNew(/no published Dev feed/);
  publish(repo.first, OLD, { signer: generateKey() });
  await isNew(/plugins\.json does not verify/);
  feed.commit({ 'dev/plugins.json.minisig': null, 'dev/integrations.json.minisig': null });
  await isNew(/plugins\.json/);
  publish('d'.repeat(40), OLD);
  await isNew(/d{40}/);
  publish(repo.first, OLD, { edit: (text) => text.replaceAll('packages/', 'elsewhere/') });
  await isNew(/names no build/);
  publish(repo.first, OLD, { edit: (text) => text.replaceAll(`"${KNOWN_TRIPLES[5]}": {`, '"another-target": {') });
  await isNew(/other targets/);
  publish(repo.first, OLD, { edit: (text) => text.replaceAll('"protocol_version": 1', '"protocol_version": 2') });
  await isNew(/protocol/);
  // Another Stable is out since: what it ships would be newer than a kept 0.3.1-dev.58.
  publish(repo.first, '0.3.0-dev.58');
  await isNew(/0\.3\.0-dev\.58/);
  publish(repo.first, OLD, { rustc: 'e'.repeat(40) });
  await isNew(/compiler/);
  publish(repo.first, OLD);
  await isNew(/compiler/, { rustc: 'unknown' });
  for (const [url, bytes] of served) served.set(url, Buffer.concat([bytes, Buffer.from(' ')]));
  await isNew(/not the ones/);
  served.clear();
  await isNew(/gone.*404/);
  // With all of it back in place, the same build keeps them.
  publish(repo.first, OLD);
  assert.deepEqual((await build(commit, NEW)).versions, every(OLD));
});

test('a package the host refuses to serve stops the build, since it does not make its plugin new', async (t) => {
  const { repo, publish, build } = world(t);
  publish(repo.first, OLD);
  const commit = repo.commit({ 'crates/mochi-exchange-okx/src/lib.rs': '// changed' });
  const lines = [];
  // One of them is enough, of a plugin that did not change.
  const answer = (url) => (url.includes('/discord-') ? { status: 403, detail: 'HTTP 403, Cloudflare ray abc-LAX' } : undefined);
  await assert.rejects(build(commit, NEW, { answer, lines }), /discord-.*HTTP 403, Cloudflare ray abc-LAX/);
  const errors = lines.filter((line) => line.startsWith('::error::'));
  assert.equal(errors.length, 1, lines.join('\n'));
  assert.match(errors[0], /The discord plugin did not change.*HTTP 403.*failed jobs/);
  assert.ok(!lines.some((line) => line.includes(`discord plugin is published at ${NEW}`)), lines.join('\n'));
  // A plugin that changed needs no download, so a refusal of its old one is nothing to it.
  const { versions } = await build(commit, NEW, { answer: (url) => (url.includes('/okx-') ? { status: 403 } : undefined) });
  assert.deepEqual(versions, { ...every(OLD), okx: NEW });
});

test('a download that fails is tried again, except for a package that is gone', async () => {
  const url = 'https://updates.example.com/packages/build/okx-target.mochiplugin';
  const attempt = async (...answers) => {
    const waits = [];
    let asked = 0;
    const get = async () => answers[Math.min(asked++, answers.length - 1)];
    const result = await fetchPackage(url, { get, wait: async (ms) => waits.push(ms) }).catch((error) => error);
    return { result, waits, asked };
  };
  const body = Buffer.from('package');
  const refused = { status: 403, detail: 'HTTP 403' };
  const dropped = { status: 0, detail: 'curl: (28) Operation timed out' };
  assert.deepEqual(await attempt({ status: 200, body }), { result: body, waits: [], asked: 1 });
  const recovered = await attempt(refused, dropped, { status: 200, body });
  assert.deepEqual([recovered.result, recovered.asked], [body, 3]);
  assert.ok(recovered.waits[0] < recovered.waits[1], String(recovered.waits));
  const never = await attempt(refused);
  assert.match(never.result.message, /okx-target\.mochiplugin.*HTTP 403/);
  assert.equal(never.asked, never.waits.length + 1);
  // Long enough for a passing fault, and short enough not to hold the runner.
  const seconds = never.waits.reduce((sum, ms) => sum + ms, 0) / 1000;
  assert.ok(seconds >= 60 && seconds <= 180, String(seconds));
  for (const status of [404, 410]) {
    const gone = await attempt({ status });
    assert.match(gone.result.message, new RegExp(`gone.*${status}`));
    assert.equal(gone.asked, 1);
  }
});
