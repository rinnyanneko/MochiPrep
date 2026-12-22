import assert from 'node:assert/strict';
import { test } from 'node:test';
import { installsIn, parseReg } from './check-windows-installer.mjs';

test('an .exe and an .msi install are told apart, and other programs are left out', () => {
  const text = [
    '',
    'HKEY_LOCAL_MACHINE\\Software\\X\\Uninstall\\MochiPrep',
    '    DisplayName    REG_SZ    MochiPrep',
    '    InstallLocation    REG_SZ    "C:\\Program Files\\MochiPrep"',
    '    UninstallString    REG_SZ    "C:\\Program Files\\MochiPrep\\uninstall.exe"',
    '    NoModify    REG_DWORD    0x1',
    '',
    'HKEY_LOCAL_MACHINE\\Software\\X\\Uninstall\\{11111111-2222-3333-4444-555555555555}',
    '    DisplayName    REG_SZ    MochiPrep',
    '    Comments    REG_SZ    ',
    '    UninstallString    REG_EXPAND_SZ    MsiExec.exe /X{11111111-2222-3333-4444-555555555555}',
    '',
    'HKEY_LOCAL_MACHINE\\Software\\X\\Uninstall\\Other',
    '    DisplayName    REG_SZ    Another MochiPrep',
    '    UninstallString    REG_SZ    other.exe',
    '',
  ].join('\r\n');
  assert.deepEqual(installsIn(parseReg(text), 'MochiPrep'), [
    { kind: 'exe', id: 'MochiPrep', folder: 'C:\\Program Files\\MochiPrep' },
    { kind: 'msi', id: '{11111111-2222-3333-4444-555555555555}', folder: '' },
  ]);
  assert.deepEqual(parseReg('ERROR: The system was unable to find the specified registry key'), []);
});
