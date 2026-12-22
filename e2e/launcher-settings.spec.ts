import { expect, test } from '@playwright/test';

type DesktopTestWindow = Window & {
  __TAURI__?: unknown;
  desktopInstalls?: string[];
  desktopPhase?: 'downloading' | 'ready' | 'waitingForStable';
  desktopChanges?: unknown;
};

test('browser Settings does not offer desktop commands', async ({ page }) => {
  await page.goto('/#settings');
  await expect(page.getByRole('heading', { name: 'Settings', exact: true })).toBeVisible();
  await expect(page.getByLabel('Update channel')).toHaveCount(0);
});

test('desktop Settings turn notifications off and send a test', async ({ page }) => {
  await page.addInitScript(() => {
    const desktop = window as DesktopTestWindow & { desktopCommands?: string[] };
    desktop.desktopCommands = [];
    const settings = { port: 8787, autostart: false, checkUpdates: true, desktopNotifications: true, updateChannel: 'stable', installedChannel: 'stable', devAvailable: true };
    desktop.__TAURI__ = {
      core: {
        invoke: async (command: string, args?: { changes?: { desktopNotifications?: boolean } }) => {
          desktop.desktopCommands?.push(command);
          switch (command) {
            case 'interface_get_settings':
              return settings;
            case 'interface_status':
              return { phase: 'idle', installedChannel: 'stable', version: '0.2.2', commit: null, progress: null, error: null, packageManaged: false, candidate: null };
            case 'interface_save_settings':
              desktop.desktopChanges = args?.changes;
              return { ...settings, ...args?.changes };
            case 'interface_test_notification':
              return null;
            default:
              throw new Error(`Unexpected desktop command ${command}`);
          }
        },
      },
    };
  });
  await page.goto('/#settings');
  const toggle = page.getByLabel('Show desktop notifications');
  await expect(toggle).toBeChecked();
  await page.getByRole('button', { name: 'Test desktop notification' }).click();
  await expect.poll(() => page.evaluate(() => (window as Window & { desktopCommands?: string[] }).desktopCommands)).toContain('interface_test_notification');
  await toggle.uncheck();
  await page.getByRole('button', { name: 'Save desktop settings' }).click();
  await expect.poll(() => page.evaluate(() => (window as DesktopTestWindow).desktopChanges)).toEqual({ desktopNotifications: false });
  await expect(toggle).not.toBeChecked();
});

test('desktop Settings distinguish installed and ready builds before handing off installation', async ({ page }) => {
  await page.addInitScript(() => {
    const desktop = window as DesktopTestWindow;
    desktop.desktopInstalls = [];
    desktop.desktopPhase = 'downloading';
    desktop.__TAURI__ = {
      core: {
        invoke: async (command: string, args?: { candidate?: string; changes?: unknown }) => {
          switch (command) {
            case 'interface_get_settings':
              return { port: 8787, autostart: false, checkUpdates: true, desktopNotifications: true, updateChannel: 'dev', installedChannel: 'dev', devAvailable: true };
            case 'interface_status':
              return {
                phase: desktop.desktopPhase, installedChannel: 'dev', version: '0.1.3-dev.42',
                commit: 'a1b2c3d'.padEnd(40, '0'), progress: 50, error: null, packageManaged: false,
                candidate: desktop.desktopPhase === 'waitingForStable' ? null : {
                  id: 'ready-dev-43', version: '0.1.3-dev.43', commit: 'e4f5a6b'.padEnd(40, '0'),
                },
              };
            case 'interface_install_update':
              if (args?.candidate) desktop.desktopInstalls?.push(args.candidate);
              return null;
            case 'interface_save_settings':
              desktop.desktopChanges = args?.changes;
              return { port: 8899, autostart: false, checkUpdates: false, desktopNotifications: true, updateChannel: 'stable', installedChannel: 'dev', devAvailable: true };
            default:
              throw new Error(`Unexpected desktop command ${command}`);
          }
        },
      },
    };
  });
  await page.goto('/#settings');
  await expect(page.getByLabel('Update channel')).toHaveValue('dev');
  await expect(page.getByText('0.1.3-dev.42 · a1b2c3d', { exact: true })).toBeVisible();
  await expect(page.getByText('0.1.3-dev.43 · e4f5a6b', { exact: true }).last()).toBeVisible();
  const installedUrl = `https://github.com/rinnyanneko/MochiPrep/commit/${'a1b2c3d'.padEnd(40, '0')}`;
  const updateUrl = `https://github.com/rinnyanneko/MochiPrep/commit/${'e4f5a6b'.padEnd(40, '0')}`;
  const updateLinks = page.getByRole('link', { name: 'e4f5a6b', exact: true });
  await expect(updateLinks).toHaveCount(2);
  await expect(updateLinks.first()).toHaveAttribute('href', updateUrl);
  await expect(updateLinks.last()).toHaveAttribute('href', updateUrl);
  await page.context().route(installedUrl, (route) => route.fulfill({ body: 'Commit details' }));
  const [commitPage] = await Promise.all([
    page.waitForEvent('popup'),
    page.getByRole('link', { name: 'a1b2c3d', exact: true }).click(),
  ]);
  await expect(commitPage).toHaveURL(installedUrl);
  await commitPage.close();
  const installButton = page.getByRole('button', { name: 'Install and restart' });
  await expect(installButton).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Check for updates' })).toBeDisabled();
  await page.evaluate(() => { (window as DesktopTestWindow).desktopPhase = 'ready'; });
  const installs = () => page.evaluate(() => (window as DesktopTestWindow).desktopInstalls);
  expect(await installs()).toEqual([]);
  await installButton.last().click();
  expect(await installs()).toEqual(['ready-dev-43']);
  await page.evaluate(() => { (window as DesktopTestWindow).desktopPhase = 'waitingForStable'; });
  await expect(page.getByText('Waiting for the next Stable release')).toBeVisible();
  await expect(installButton).toHaveCount(0);
  await page.getByLabel('Backend port').fill('8899');
  await page.getByRole('button', { name: 'Save desktop settings' }).click();
  expect(await page.evaluate(() => (window as DesktopTestWindow).desktopChanges)).toEqual({ port: '8899' });
  await expect(page.getByLabel('Update channel')).toHaveValue('stable');
});

// A status that cannot be read says nothing about which channel is installed.
test('the warning about Stable plugins stays when the status cannot be read', async ({ page }) => {
  await page.addInitScript(() => {
    (window as DesktopTestWindow).__TAURI__ = {
      core: {
        invoke: async (command: string) => {
          if (command !== 'interface_get_settings') throw new Error(`No answer to ${command}`);
          return { port: 8787, autostart: false, checkUpdates: true, desktopNotifications: true, updateChannel: 'dev', installedChannel: 'dev', devAvailable: true };
        },
      },
    };
  });
  await page.goto('/#settings');
  await expect(page.getByTestId('stable-plugins-warning')).toHaveCount(0);
  await page.getByLabel('Update channel').selectOption('stable');
  await expect(page.getByTestId('stable-plugins-warning')).toBeVisible();
});
