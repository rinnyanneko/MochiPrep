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
  assert.throws(() => cliPath('sign-key', path.join(root, '..', 'secret.key'), [root]), /--sign-key must be inside/);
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
