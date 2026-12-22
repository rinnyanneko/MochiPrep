#!/usr/bin/env node
// Installs, updates and removes the Windows installer for real, and checks that MochiPrep is there
// exactly once each time (crates/mochi-launcher/windows/install-scope.nsh). For CI's Windows
// machines: it refuses to run where MochiPrep is already installed.
//
//   node scripts/check-windows-installer.mjs
//
// It takes the installers from two folders where it is started: `installer-check/new` has the
// setup .exe to check, and `installer-check/old` may have the .exe and the .msi of a release from
// before the .exe asked who to install for. The product is what their names start with. Without
// administrator rights, the checks that need them are skipped and say so.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { isMain } from './is-main.mjs';

const UNINSTALL = String.raw`Software\Microsoft\Windows\CurrentVersion\Uninstall`;
const NEEDS_ADMIN = 740;
const CONFLICT = 2;

/** `reg query` output as `[{ key, values }]`. */
export function parseReg(text) {
  const keys = [];
  for (const line of text.split(/\r?\n/)) {
    if (line.startsWith('HKEY_')) keys.push({ key: line.trim(), values: {} });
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

/** Windows's own program, by full path: Git Bash has another whoami. */
const system = (program) => path.join(process.env.SystemRoot, 'System32', program);

function main() {
  const installer = (folder, ending) => {
    const directory = path.resolve('installer-check', folder);
    const files = existsSync(directory) ? readdirSync(directory).filter((file) => file.endsWith(ending)) : [];
    assert.ok(files.length < 2, `more than one *${ending} in ${directory}`);
    return files[0] && path.join(directory, files[0]);
  };
  const setup = installer('new', '-setup.exe');
  assert.ok(setup, 'no *-setup.exe in installer-check/new');
  const oldSetup = installer('old', '-setup.exe');
  const oldMsi = installer('old', '.msi');
  const name = path.basename(setup).split('_')[0];
  const mine = path.join(process.env.LOCALAPPDATA, name);
  const everyones = path.join(process.env.ProgramW6432 ?? process.env.ProgramFiles, name);
  // The mandatory level in this process's token: high or system. An administrator's ordinary
  // process has a lower one.
  const groups = spawnSync(system('whoami.exe'), ['/groups'], { encoding: 'utf8' });
  assert.equal(groups.status, 0, 'whoami /groups failed');
  const admin = /S-1-16-(12288|16384)\b/.test(groups.stdout);

  const run = (file, ...options) => {
    const done = spawnSync(file, options, { stdio: 'ignore', timeout: 120_000 });
    if (done.error) throw done.error;
    return done.status;
  };
  const hive = (root) => installsIn(parseReg(
    spawnSync(system('reg.exe'), ['query', `${root}\\${UNINSTALL}`, '/s', '/reg:64'], { encoding: 'utf8', maxBuffer: 1 << 26 }).stdout), name);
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

  const replacesMsi = (title, installed, ...options) => check(title, oldMsi && 'admin', () => {
    assert.equal(run(system('msiexec.exe'), '/i', oldMsi, '/qn', '/norestart'), 0);
    assert.deepEqual(state(), installed);
    assert.equal(run(setup, ...options), 0);
    assert.deepEqual(state(), EVERYONE);
    const shortcut = path.join(process.env.ProgramData, 'Microsoft', 'Windows', 'Start Menu', 'Programs', `${name}.lnk`);
    assert.ok(existsSync(shortcut), `${shortcut} is missing`);
    uninstall(everyones);
  });

  assert.deepEqual(state(), NONE, `${name} is already installed here, so nothing was tried`);

  // First, while the computer has never had an .exe install.
  replacesMsi('an update replaces the .msi install, for everyone', EVERYONE_MSI, '/P', '/UPDATE');
  replacesMsi('a silent install replaces the .msi install, for everyone', EVERYONE_MSI, '/S');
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
  // The .exe leaves its folder in the registry when it is uninstalled, and the .msi goes there.
  replacesMsi('an update replaces an .msi install in the folder of an earlier .exe install',
    { ...NONE, all: ['msi'], inUserFolder: true }, '/P', '/UPDATE');
}

if (isMain(import.meta.url)) main();
