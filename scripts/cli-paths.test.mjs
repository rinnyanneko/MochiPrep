import assert from 'node:assert/strict';
import path from 'node:path';
import { test } from 'node:test';
import { allowedRoots, cliPath, oneLine } from './cli-paths.mjs';

const root = path.resolve('/work/repo');

test('a path inside an allowed root resolves to an absolute path', () => {
  assert.equal(cliPath('out', path.join(root, 'target', 'okx.mochiplugin'), [root]), path.join(root, 'target', 'okx.mochiplugin'));
  assert.equal(cliPath('out', root, [root]), root);
});

test('a path outside every allowed root is refused with the option name', () => {
  assert.throws(() => cliPath('sign-key', path.join(root, '..', 'secret.key'), [root]), /--sign-key must be inside the repository, the current directory, the system temp directory or \$RUNNER_TEMP$/);
  assert.throws(() => cliPath('out', path.resolve('/etc/passwd'), [root]), /--out must be inside/);
  // A sibling directory that only shares a prefix is outside.
  assert.throws(() => cliPath('out', path.resolve('/work/repo-evil/x'), [root]), /--out must be inside/);
});

test('RUNNER_TEMP is allowed only when set', () => {
  const ci = path.resolve('/ci/tmp');
  assert.ok(allowedRoots({ RUNNER_TEMP: ci }, root).includes(ci));
  assert.ok(!allowedRoots({}, root).includes(ci));
});

test('oneLine removes line breaks', () => {
  assert.equal(oneLine('bad\nINFO forged\r\nline'), 'bad INFO forged line');
});

test('readCliFile and writeCliFile refuse a path outside the roots before touching it', async () => {
  const { mkdtempSync, existsSync } = await import('node:fs');
  const { tmpdir } = await import('node:os');
  const { readCliFile, writeCliFile } = await import('./cli-paths.mjs');
  const dir = mkdtempSync(path.join(tmpdir(), 'cli-paths-'));
  const inner = path.join(dir, 'inner');
  const file = path.join(inner, '..', 'outside.txt');
  assert.throws(() => writeCliFile('out', file, 'x', undefined, [inner]), /--out must be inside/);
  assert.equal(existsSync(path.join(dir, 'outside.txt')), false);
  writeCliFile('out', path.join(dir, 'ok.txt'), 'hello', undefined, [dir]);
  assert.equal(readCliFile('in', path.join(dir, 'ok.txt'), 'utf8', [dir]), 'hello');
  assert.throws(() => readCliFile('in', path.join(dir, 'ok.txt'), 'utf8', [inner]), /--in must be inside/);
});
