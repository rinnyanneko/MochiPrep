#!/usr/bin/env node
// Installs, updates and removes the Windows installer for real, and checks that MochiPrep is there
// exactly once each time (crates/mochi-launcher/windows/install-scope.nsh). For CI's Windows
// machines: it refuses to run where MochiPrep is already installed.
//
//   node scripts/check-windows-installer.mjs --setup <setup.exe> [--old-setup <setup.exe>] [--old-msi <file.msi>]
//        [--name MochiPrep]
//
// The old installers are from a release before the .exe asked who to install for. Without
// administrator rights, the checks that need them are skipped and say so.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { parseArgs } from 'node:util';
import { isMain } from './is-main.mjs';

const UNINSTALL = 'Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall';
const NEEDS_ADMIN = 740;
const CONFLICT = 2;

/** `reg query` output as `[{ key, values }]`. */
export function parseReg(text) {
  const keys = [];
  for (const line of text.split(/\r?\n/)) {
    if (/^HKEY_/.test(line)) keys.push({ key: line.trim(), values: {} });
    const value = /^ {4}(.+?) {4}REG_\w+(?: {4}(.*))?$/.exec(line);
    if (value && keys.length) keys.at(-1).values[value[1]] = value[2] ?? '';
  }
  return keys;
}

/** The installs in a registry hive: the .exe's key has the product's name, the .msi's its code. */
export function installsIn(keys, name) {
  return keys.filter(({ values }) => values.DisplayName === name && values.UninstallString).map(({ key, values }) => ({
    kind: /msiexec/i.test(values.UninstallString) ? 'msi' : 'exe',
    id: key.split('\\').at(-1),
    folder: (values.InstallLocation ?? '').replaceAll('"', ''),
  }));
}

function main() {
  const { values: args } = parseArgs({ options: {
    setup: { type: 'string' }, 'old-setup': { type: 'string' }, 'old-msi': { type: 'string' },
    name: { type: 'string', default: 'MochiPrep' },
  } });
  assert.ok(args.setup, 'usage: --setup <setup.exe>');
  const { name } = args;
  const setup = path.resolve(args.setup);
  const oldSetup = args['old-setup'] && path.resolve(args['old-setup']);
  const oldMsi = args['old-msi'] && path.resolve(args['old-msi']);
  const mine = path.join(process.env.LOCALAPPDATA, name);
  const everyones = path.join(process.env.ProgramW6432 ?? process.env.ProgramFiles, name);
  // The mandatory level in this process's token: high or system. An administrator's ordinary
  // process has a lower one. By full path, because Git Bash has another whoami.
  const whoami = path.join(process.env.SystemRoot, 'System32', 'whoami.exe');
  const groups = spawnSync(whoami, ['/groups'], { encoding: 'utf8' });
  assert.equal(groups.status, 0, 'whoami /groups failed');
  const admin = /S-1-16-(12288|16384)\b/.test(groups.stdout);

  const run = (file, ...options) => {
    const done = spawnSync(file, options, { stdio: 'ignore', timeout: 120_000 });
    if (done.error) throw done.error;
    return done.status;
  };
  const hive = (root) => installsIn(parseReg(
    spawnSync('reg', ['query', `${root}\\${UNINSTALL}`, '/s', '/reg:64'], { encoding: 'utf8', maxBuffer: 1 << 26 }).stdout), name);
  const programs = (folder) => (existsSync(folder) ? readdirSync(folder).filter((f) => f.endsWith('.exe') && f !== 'uninstall.exe') : []);
  const state = () => ({
    user: hive('HKCU').map((i) => i.kind), all: hive('HKLM').map((i) => i.kind),
    inUserFolder: programs(mine).length > 0, inProgramFiles: programs(everyones).length > 0,
  });
  const NONE = { user: [], all: [], inUserFolder: false, inProgramFiles: false };
  const ONLY_ME = { ...NONE, user: ['exe'], inUserFolder: true };
  const EVERYONE = { ...NONE, all: ['exe'], inProgramFiles: true };
  const EVERYONE_MSI = { ...EVERYONE, all: ['msi'] };

  /** The uninstaller goes on in a copy of itself after it returns. */
  const settle = (expected) => {
    const end = Date.now() + 30_000;
    while (JSON.stringify(state()) !== JSON.stringify(expected) && Date.now() < end) {
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 250);
    }
    assert.deepEqual(state(), expected);
  };
  const uninstall = (folder) => {
    assert.equal(run(path.join(folder, 'uninstall.exe'), '/S'), 0);
    settle(NONE);
  };
  const check = (title, needs, steps) => {
    if (needs === 'admin' && !admin) return console.log(`skip  ${title} (needs administrator rights)`);
    if (needs === undefined) return console.log(`skip  ${title} (no old installer given)`);
    steps();
    console.log(`ok    ${title}`);
  };

  assert.deepEqual(state(), NONE, `${name} is already installed here, so nothing was tried`);

  check('a new install is only for the current user, and so is its update', true, () => {
    assert.equal(run(setup, '/S'), 0);
    assert.deepEqual(state(), ONLY_ME);
    assert.equal(run(setup, '/P', '/UPDATE'), 0);
    assert.deepEqual(state(), ONLY_ME);
    assert.equal(run(setup, '/S', '/AllUsers'), CONFLICT);
    assert.deepEqual(state(), ONLY_ME);
    uninstall(mine);
  });
  check('an update of an older .exe install stays where it was', oldSetup, () => {
    assert.equal(run(oldSetup, '/S'), 0);
    assert.deepEqual(state(), ONLY_ME);
    assert.equal(run(setup, '/P', '/UPDATE'), 0);
    assert.deepEqual(state(), ONLY_ME);
    uninstall(mine);
  });
  if (!admin) {
    check('an install for everyone without administrator rights changes nothing', true, () => {
      assert.equal(run(setup, '/S', '/AllUsers'), NEEDS_ADMIN);
      assert.deepEqual(state(), NONE);
    });
  }
  check('an install for everyone, and so is its update', 'admin', () => {
    assert.equal(run(setup, '/S', '/AllUsers'), 0);
    assert.deepEqual(state(), EVERYONE);
    assert.equal(run(setup, '/P', '/UPDATE'), 0);
    assert.deepEqual(state(), EVERYONE);
    assert.equal(run(setup, '/S', '/CurrentUser'), CONFLICT);
    assert.deepEqual(state(), EVERYONE);
    uninstall(everyones);
  });
  for (const [how, options] of [['an update', ['/P', '/UPDATE']], ['a silent install', ['/S']]]) {
    check(`${how} replaces the .msi install, for everyone`, oldMsi && 'admin', () => {
      assert.equal(run('msiexec', '/i', oldMsi, '/qn', '/norestart'), 0);
      assert.deepEqual(state(), EVERYONE_MSI);
      assert.equal(run(setup, ...options), 0);
      assert.deepEqual(state(), EVERYONE);
      const shortcut = path.join(process.env.ProgramData, 'Microsoft\\Windows\\Start Menu\\Programs', `${name}.lnk`);
      assert.ok(existsSync(shortcut), `${shortcut} is missing`);
      uninstall(everyones);
    });
  }
}

if (isMain(import.meta.url)) main();
