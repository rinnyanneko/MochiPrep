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

test('what is typed into the ticket survives the window turning narrow and back', async ({ page, request }) => {
  await openTrading(page, request, 'Layout resize');
  const stop = page.getByLabel('Stop loss', { exact: true });
  await stop.fill('12345');
  const desktop = page.viewportSize()!;
  await page.setViewportSize({ width: 800, height: 900 });
  await expect(stop).toBeHidden();
  await page.getByTestId('open-ticket').click();
  await expect(stop).toHaveValue('12345');
  // Tab stays in the sheet, both ways round.
  const close = page.getByRole('dialog').getByRole('button', { name: 'Close', exact: true });
  await page.keyboard.press('Shift+Tab');
  await expect(page.getByRole('button', { name: 'Review LONG' })).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(close).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(stop).toBeHidden();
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
