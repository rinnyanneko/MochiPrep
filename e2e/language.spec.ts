import { expect, test } from '@playwright/test';
import { freshAccount, seed } from './seed';

// The file name matters: this creates an account, so it must sort after agents.spec.
test('language and trading terms apply at once, name an exit as a close, and survive a reload', async ({ page }) => {
  await page.goto('/#settings');
  await page.getByTestId('language').selectOption('zh-Hant');
  await expect(page.getByRole('heading', { name: '設定', exact: true })).toBeVisible();
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-Hant');
  await page.getByTestId('direction-terms').selectOption('local-long-short');
  await page.getByTestId('profit-term').selectOption('custom');
  await page.getByTestId('term-pnl').fill('賺賠');
  const preview = page.getByTestId('terms-preview');
  await expect(preview).toContainText('開多');
  await expect(preview).toContainText('平多');
  await expect(preview).toContainText('淨賺賠');
  // An unusable word is refused in place and the last good one stays.
  await page.getByTestId('term-pnl').fill('');
  await expect(page.getByRole('alert').filter({ hasText: '12' })).toBeVisible();
  await expect(preview).toContainText('淨賺賠');

  await page.reload();
  await expect(page.getByTestId('language')).toHaveValue('zh-Hant');
  await expect(page.getByTestId('direction-terms')).toHaveValue('local-long-short');
  await expect(page.getByTestId('term-pnl')).toHaveValue('賺賠');

  // The local words follow the language, and English has none of its own to offer.
  const directions = page.getByTestId('direction-terms').locator('option');
  await page.getByTestId('language').selectOption('ja');
  await expect(directions).toHaveText(['LONG / SHORT', 'BUY / SELL', 'ロング / ショート', '買い / 売り', 'カスタム']);
  await expect(preview).toContainText('新規ロング');
  await page.getByTestId('language').selectOption('en');
  await expect(directions).toHaveText(['LONG / SHORT', 'BUY / SELL', 'Custom']);
  await expect(page.getByTestId('direction-terms')).toHaveValue('long-short');
  await page.getByTestId('language').selectOption('zh-Hant');
  await expect(page.getByTestId('direction-terms')).toHaveValue('local-long-short');

  await page.getByRole('button', { name: '交易', exact: true }).click();
  await page.getByRole('button', { name: '新增帳戶' }).click();
  const create = page.getByRole('dialog');
  await create.getByPlaceholder('我的模擬帳戶').fill('E2E language');
  await create.getByRole('button', { name: '建立' }).click();
  await expect(create).toHaveCount(0);
  const clock = page.getByTestId('replay-time');
  const before = await clock.textContent();
  await page.getByRole('button', { name: '前進 15 分鐘' }).click();
  await expect(clock).not.toHaveText(before ?? '');

  await page.getByTestId('order-ticket').getByRole('button', { name: '檢視做多' }).click();
  await page.getByRole('dialog').getByRole('button', { name: '下單' }).click();
  const position = page.getByTestId('position-row');
  await expect(position).toHaveCount(1);
  await position.getByRole('button', { name: '平倉', exact: true }).click();
  await expect(position).toHaveCount(0);

  await page.getByRole('button', { name: '紀錄', exact: true }).click();
  await page.getByRole('tab', { name: /^成交/ }).click();
  const fills = page.getByTestId('fill-row');
  await expect(fills).toHaveCount(2);
  // Newest first: the SELL that ended the long says so, and nothing reads as a new short.
  await expect(fills.nth(0)).toContainText('平多');
  await expect(fills.nth(1)).toContainText('開多');
  await expect(page.getByTestId('fill-row').filter({ hasText: '開空' })).toHaveCount(0);
});

test('a language that loads while an order is under review reaches the whole dialog', async ({ page, request }) => {
  await seed(request);
  await freshAccount(request, 'Late language');
  let finish = () => {};
  const held = new Promise<void>((resolve) => { finish = resolve; });
  await page.route('**/locales/ja.json*', async (route) => {
    await held;
    await route.continue();
  });
  await page.goto('/#settings');
  await page.getByTestId('language').selectOption('ja');
  await page.getByRole('button', { name: /^(Paper Trading|Trading)$/ }).click();
  await page.getByLabel('Paper account').selectOption({ label: 'Late language' });
  await page.getByRole('button', { name: 'Review LONG' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText('Estimated fee')).toBeVisible();
  finish();
  await expect(page.locator('html')).toHaveAttribute('lang', 'ja');
  await expect(dialog.getByText('Estimated fee')).toHaveCount(0);
  await expect(dialog.getByText('USDT').first()).toBeVisible();
});
