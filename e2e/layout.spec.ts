import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { freshAccount, seed, TRADING_NAV } from './seed';

/** A quote to fill against, and an account of the test's own with nothing open. */
async function openTrading(page: Page, request: APIRequestContext, account: string) {
  await seed(request);
  await freshAccount(request, account);
  await page.goto('/#trading');
  await page.getByRole('button', { name: 'Step 15 minutes' }).click();
  await page.getByLabel('Paper account').selectOption({ label: account });
  await expect(page.getByTestId('position-row')).toHaveCount(0);
}
const closeAll = async (page: Page) => {
  await page.getByTestId('position-row').getByRole('button', { name: 'Close', exact: true }).click();
  await expect(page.getByTestId('position-row')).toHaveCount(0);
};

test('an open position and its close button are in view without scrolling at 1440x900, in every language', async ({ page, request }) => {
  await openTrading(page, request, 'Layout desktop');
  await page.getByRole('button', { name: 'Review LONG' }).click();
  await page.getByRole('button', { name: 'Place order' }).click();
  await expect(page.getByTestId('position-row')).toHaveCount(1);
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(page.getByTestId('position-row').getByRole('button', { name: 'Close', exact: true })).toBeInViewport({ ratio: 1 });
  // The message about the fill is still up, and does not cover the row's buttons.
  await expect(page.getByRole('status').getByText(/^Filled/)).toBeVisible();
  await page.getByRole('button', { name: /^Edit stop and target for/ }).click({ timeout: 2000 });
  await page.getByRole('dialog').getByRole('button', { name: 'Close', exact: true }).click();
  for (const locale of ['zh-Hant', 'zh-Hans', 'ja', 'en']) {
    await page.evaluate((value) => localStorage.setItem('mochi.locale', value), locale);
    await page.reload();
    await expect(page.locator('html')).toHaveAttribute('lang', locale);
    await page.locator('select').filter({ hasText: 'Layout desktop' }).selectOption({ label: 'Layout desktop' });
    await expect(page.getByTestId('position-row').getByRole('button').last()).toBeInViewport({ ratio: 1 });
  }
  await closeAll(page);
});

test('a phone shows five pages, at most two top rows and no sideways scroll, and can place an order', async ({ page, request }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await openTrading(page, request, 'Layout phone');
  const entries = page.getByRole('navigation', { name: 'Main' }).getByRole('button');
  await expect(entries).toHaveCount(5);
  for (const entry of await entries.all()) await expect(entry).toBeInViewport({ ratio: 1 });
  expect((await page.locator('header').boundingBox())!.height).toBeLessThanOrEqual(100);
  expect(await page.evaluate(() => document.querySelector('main')!.scrollWidth - document.querySelector('main')!.clientWidth)).toBe(0);

  await page.getByTestId('open-ticket').click();
  await page.getByRole('button', { name: 'Review LONG' }).click();
  await page.getByRole('button', { name: 'Place order', exact: true }).click();
  await expect(page.getByTestId('position-row')).toHaveCount(1);
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await closeAll(page);
});

test('at 320px every control of the top bar is in view', async ({ page, request }) => {
  await seed(request);
  await page.setViewportSize({ width: 320, height: 700 });
  // Recorded history has the longer name; offline the server only plays the synthetic tape.
  await page.route('**/api/state', async (route) => {
    const response = await route.fetch();
    const state = await response.json();
    for (const feed of state.feeds) if (feed.state === 'OFFLINE_REPLAY') feed.provider = 'OKX history replay';
    await route.fulfill({ response, json: state });
  });
  for (const locale of ['en', 'zh-Hant', 'zh-Hans', 'ja']) {
    await page.goto('/');
    await page.evaluate((value) => localStorage.setItem('mochi.locale', value), locale);
    await page.reload();
    await expect(page.locator('html')).toHaveAttribute('lang', locale);
    await expect(page.getByTestId('replay-controls')).toBeVisible();
    if (locale === 'en') await expect(page.getByTestId('feed-status')).toHaveText('OKX history replay');
    for (const button of await page.locator('header').getByRole('button').all()) await expect(button).toBeInViewport({ ratio: 1 });
  }
});

test("History never shows one account's orders under another", async ({ page, request }) => {
  await seed(request);
  // Known before the page opens: either account may be the one it opens on.
  const withOrders = await freshAccount(request, 'History A');
  const failing = await freshAccount(request, 'History B');
  await page.route(/\/api\/accounts\/[^/]+\/orders/, async (route) => {
    const id = /accounts\/([^/]+)/.exec(route.request().url())![1]!;
    if (id !== withOrders) return route.fulfill({ status: 500, json: { error: 'No orders today' } });
    return route.fulfill({ json: [{ id: 'a1', accountId: id, symbol: 'BTCUSDT', side: 'BUY', type: 'MARKET', status: 'CANCELED', quantity: '1', price: null, avgFillPrice: null, filledQuantity: '0', leverage: 1, reduceOnly: false, closePosition: false, createdAt: 1, updatedAt: 1 }] });
  });
  await page.goto('/#history/orders');
  const picker = page.getByLabel('Paper account');
  await picker.selectOption(withOrders);
  await expect(page.getByRole('cell', { name: 'BTCUSDT' })).toBeVisible();
  await picker.selectOption(failing);
  await expect(page.getByRole('alert')).toBeVisible();
  await expect(page.getByRole('cell', { name: 'BTCUSDT' })).toHaveCount(0);
});

test('a plugin upload that ends under another category still asks for approval', async ({ page }) => {
  let finish = () => {};
  const held = new Promise<void>((resolve) => { finish = resolve; });
  await page.route('**/api/exchange-plugins/upload', async (route) => {
    await held;
    await route.fulfill({ json: { pending: { token: 't', id: 'other', name: 'Other exchange', version: '1.0.0', keyId: 'K', publisherKey: 'P', domains: ['example.com'] } } });
  });
  await page.goto('/#settings/exchanges');
  const uploading = page.waitForRequest('**/api/exchange-plugins/upload');
  await page.getByLabel('Plugin package').setInputFiles({ name: 'other.mochiplugin', mimeType: 'application/octet-stream', buffer: Buffer.from('x') });
  await uploading;
  await page.getByRole('tab', { name: 'General' }).click();
  finish();
  await expect(page.getByRole('dialog', { name: 'Trust Other exchange?' })).toBeVisible();
});

test('an integration upload that ends under another category still asks for approval', async ({ page }) => {
  let finish = () => {};
  const held = new Promise<void>((resolve) => { finish = resolve; });
  await page.route('**/api/integrations/upload', async (route) => {
    await held;
    await route.fulfill({ json: { pending: { token: 't', id: 'chat', name: 'Some chat', version: '1.0.0', official: false, keyId: 'K', publisherKey: 'P', domains: ['example.com'], scopes: ['notify'], newScopes: ['notify'] } } });
  });
  await page.goto('/#settings/integrations');
  const uploading = page.waitForRequest('**/api/integrations/upload');
  await page.getByLabel('Integration package').setInputFiles({ name: 'chat.mochiplugin', mimeType: 'application/octet-stream', buffer: Buffer.from('x') });
  await uploading;
  await page.getByRole('tab', { name: 'General' }).click();
  finish();
  const dialog = page.getByRole('dialog', { name: 'Trust Some chat?' });
  await expect(dialog).toContainText('This plugin runs as you, with no sandbox.');
  await expect(dialog.getByRole('button', { name: 'Approve plugin' })).toBeDisabled();
});

// The feed is made up: a real one would open a port on this computer's network.
test('a feed link shown once is hidden again after leaving its page or its category', async ({ page }) => {
  const on = { desktop: 'on', discord: 'on' };
  const routing = { agentPaused: on, syncLost: on, reconnectFailed: on, positionChanged: on, signalNew: on, ipRefused: on, pingDiscord: [], lookupPublicIp: false, rss: ['agentPaused'] };
  await page.route('**/api/settings/notifications', (route) => route.fulfill({ json: { discord: false, rss: { port: 8788, problem: null }, routing, locked: false, unreadable: [], plugins: [] } }));
  await page.route('**/api/settings/notifications/rss/links', (route) => route.fulfill({ json: { links: [{ network: null, url: 'http://127.0.0.1:8788/rss/made-up-key' }] } }));
  await page.goto('/#settings/integrations');
  const link = page.getByText('made-up-key');
  const open = () => page.getByRole('button', { name: 'Settings for RSS feed' }).click();
  const show = page.getByRole('button', { name: 'Show the link' });
  await open();
  await show.click();
  await expect(link).toBeVisible();
  await page.getByRole('button', { name: 'All integrations' }).filter({ visible: true }).click();
  await open();
  await expect(show).toBeVisible();
  await expect(link).toHaveCount(0);

  await show.click();
  await expect(link).toBeVisible();
  await page.getByRole('tab', { name: 'General' }).click();
  await page.getByRole('tab', { name: 'Integrations' }).click();
  await expect(show).toBeVisible();
  await expect(link).toHaveCount(0);
});

test('what is typed into the ticket survives the window turning narrow and back', async ({ page, request }) => {
  await openTrading(page, request, 'Layout resize');
  const stop = page.getByLabel('Stop loss', { exact: true });
  await stop.fill('12345');
  const desktop = page.viewportSize()!;
  await page.setViewportSize({ width: 800, height: 900 });
  await expect(stop).toBeHidden();
  await page.getByTestId('open-ticket').click();
  await expect(stop).toHaveValue('12345');
  // The page behind is out of reach for a screen reader too, until the sheet closes.
  const behind = page.locator('[inert]').filter({ has: page.getByRole('navigation', { name: 'Main' }) });
  await expect(behind).toHaveCount(1);
  await expect(page.locator('[inert]').filter({ has: page.getByTestId('order-ticket') })).toHaveCount(0);
  // Tab stays in the sheet, both ways round.
  const close = page.getByRole('dialog').getByRole('button', { name: 'Close', exact: true });
  await page.keyboard.press('Shift+Tab');
  await expect(page.getByRole('button', { name: 'Review LONG' })).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(close).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(stop).toBeHidden();
  await expect(page.locator('[inert]')).toHaveCount(0);
  await page.setViewportSize(desktop);
  await expect(stop).toHaveValue('12345');
});

test('old addresses open the new place, and back returns to the last tab', async ({ page }) => {
  for (const [old, tab] of [['agents', 'Agents'], ['arena', 'Arena']] as const) {
    await page.goto(`/#${old}`);
    await expect(page.getByRole('tab', { name: tab })).toHaveAttribute('aria-selected', 'true');
  }
  for (const old of ['markets', 'paper']) {
    await page.goto(`/#${old}`);
    await expect(page.getByTestId('trading-chart')).toBeVisible();
  }
  await page.goto('/#settings');
  await page.getByRole('tab', { name: 'Security' }).click();
  await page.getByRole('tab', { name: 'Notifications' }).click();
  await page.goBack();
  await expect(page.getByRole('tab', { name: 'Security' })).toHaveAttribute('aria-selected', 'true');
  await page.reload();
  await expect(page.getByRole('tab', { name: 'Security' })).toHaveAttribute('aria-selected', 'true');

  // A page that remembers its tab still puts it in the address, and the address wins.
  await page.goto('/#history/fills');
  await expect(page.getByRole('tab', { name: 'Fills' })).toHaveAttribute('aria-selected', 'true');
  await page.getByRole('tab', { name: 'Ledger' }).click();
  await expect(page).toHaveURL(/#history\/ledger$/);
  await page.getByRole('button', { name: /^Dashboard/ }).click();
  await page.getByRole('button', { name: 'History', exact: true }).click();
  await expect(page.getByRole('tab', { name: 'Ledger' })).toHaveAttribute('aria-selected', 'true');
  await page.goBack();
  await page.goBack();
  await page.goBack();
  await expect(page.getByRole('tab', { name: 'Fills' })).toHaveAttribute('aria-selected', 'true');
});

test('the sidebar collapses to icons, stays so after a reload, and keeps its names', async ({ page }) => {
  await page.goto('/');
  const sidebar = page.locator('aside');
  const wide = (await sidebar.boundingBox())!.width;
  await page.getByRole('button', { name: 'Collapse the menu' }).click();
  await page.reload();
  await expect(page.getByRole('button', { name: 'Expand the menu' })).toBeVisible();
  expect((await sidebar.boundingBox())!.width).toBeLessThan(wide / 2);
  await expect(page.getByRole('button', { name: /^Stop all agents/ })).toBeVisible();
  await page.getByRole('button', { name: TRADING_NAV }).click();
  await expect(page.getByTestId('trading-chart')).toBeVisible();
  await page.getByRole('button', { name: 'Expand the menu' }).click();
  expect((await sidebar.boundingBox())!.width).toBe(wide);
});
