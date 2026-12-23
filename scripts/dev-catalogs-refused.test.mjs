// Apart from dev-catalogs.test.mjs, so the two run at the same time: git makes both slow on Windows.
import assert from 'node:assert/strict';
import { test } from 'node:test';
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
  await isNew(/404/);
  // With all of it back in place, the same build keeps them.
  publish(repo.first, OLD);
  assert.deepEqual((await build(commit, NEW)).versions, every(OLD));
});
