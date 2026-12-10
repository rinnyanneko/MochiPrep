import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { MAX_PARTS, PART_SIZE, SPLIT_ABOVE, splitLarge } from './update-parts.mjs';

test('parts stay under the 100 MB upload limit', () => {
  assert.ok(SPLIT_ABOVE < 100_000_000 && PART_SIZE < 100_000_000);
  assert.ok(PART_SIZE <= SPLIT_ABOVE);
});

test('a bundle at the limit stays whole; one above it is split and removed', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'mochi-parts-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, 'whole'), 'x'.repeat(10));
  assert.equal(splitLarge(dir, 'whole', { splitAbove: 10, partSize: 4 }), null);
  assert.equal(readFileSync(join(dir, 'whole'), 'utf8'), 'x'.repeat(10));
  writeFileSync(join(dir, 'big'), '0123456789a');
  assert.deepEqual(splitLarge(dir, 'big', { splitAbove: 10, partSize: 4 }), [
    { name: 'big.part1', size: 4 }, { name: 'big.part2', size: 4 }, { name: 'big.part3', size: 3 },
  ]);
  assert.equal(existsSync(join(dir, 'big')), false);
  assert.equal(['1', '2', '3'].map((n) => readFileSync(join(dir, `big.part${n}`), 'utf8')).join(''), '0123456789a');
});

test('a bundle needing more parts than the launcher takes is refused', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'mochi-parts-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, 'huge'), 'x'.repeat(MAX_PARTS + 1));
  assert.throws(() => splitLarge(dir, 'huge', { splitAbove: 0, partSize: 1 }), /parts/);
  assert.equal(existsSync(join(dir, 'huge')), true);
});
