import { expect, test } from '@playwright/test';
import { seed, TRADING_NAV } from './seed';

// Sorts after agents.spec, since creating an agent here also creates a paper account.
test('an agent picks several pairs and one cycle decides each of them', async ({ page, request }) => {
  await seed(request);
  await page.goto('/');
  await page.getByRole('button', { name: 'AI', exact: true }).click();
  await page.getByRole('button', { name: 'New agent' }).click();
  const form = page.getByRole('dialog');
  await form.getByPlaceholder('Careful Kinako').fill('Pair Pudding');
  await form.getByLabel('AI provider').selectOption({ label: 'E2E model' });
  const pairs = form.getByRole('group', { name: 'Pairs' });
  await expect(pairs.getByRole('button', { name: 'BTC', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await pairs.getByRole('button', { name: 'ETH', exact: true }).click();
  await expect(form.getByText('Pairs (2 of up to 10)')).toBeVisible();
  await form.getByRole('button', { name: 'Create agent' }).click();
  await expect(form).toHaveCount(0);

  const card = page.getByTestId('agent-card').filter({ hasText: 'Pair Pudding' });
  await expect(card).toContainText('BTCUSDT, ETHUSDT');
  await card.getByRole('button', { name: 'Run one cycle' }).click();
  // One model call, one decision per pair.
  const rows = page.getByTestId('decision-row');
  await expect(rows).toHaveCount(2);
  await expect(rows.filter({ hasText: 'BTCUSDT' })).toHaveCount(1);
  await expect(rows.filter({ hasText: 'ETHUSDT' })).toHaveCount(1);

  await page.getByRole('tab', { name: 'Arena' }).click();
  await page.getByRole('group', { name: 'Arena market' }).getByRole('button', { name: 'OKX', exact: true }).click();
  await expect(page.getByText('No agents on OKX accounts yet')).toBeVisible();
});

test('a built-in pair can be removed and restored', async ({ page }) => {
  await page.goto('/#settings');
  await page.getByRole('tab', { name: 'Exchanges' }).click();
  const list = page.getByTestId('pair-list');
  await expect(list).toContainText('LINKUSDT');
  await list.getByRole('button', { name: 'Remove LINKUSDT' }).click();
  await expect(list).not.toContainText('LINKUSDT');
  await page.getByRole('button', { name: TRADING_NAV }).click();
  await expect(page.locator('option[value="ETHUSDT"]').first()).toBeAttached();
  await expect(page.locator('option[value="LINKUSDT"]')).toHaveCount(0);

  await page.goto('/#settings');
  await page.getByRole('tab', { name: 'Exchanges' }).click();
  await page.getByRole('button', { name: 'Restore built-in pairs' }).click();
  await expect(list).toContainText('LINKUSDT');
  await expect(page.getByRole('button', { name: 'Restore built-in pairs' })).toHaveCount(0);
});

// The e2e backend is offline and plays the synthetic tape, so the recorded history is stubbed.
test('the replay downloads only the ticked pairs', async ({ page }) => {
  const day = 86_400_000;
  const latest = Math.floor(Date.now() / day) * day;
  await page.route('**/api/replay/data', (route) => route.fulfill({
    json: {
      history: true, loaded: null, chosen: null, chosenReady: false, latest, maxDays: 90, warmupDays: 4, bytesPerBar: 57,
      pairs: ['BTCUSDT', 'ETHUSDT'], requiredPairs: ['ETHUSDT'], maxPairs: 20,
      saved: [{ start: latest - 9 * day, end: latest - 2 * day, pairs: ['BTCUSDT'], complete: true, bytes: 900_000, inUse: false }],
    },
  }));
  const plan = { span: {}, range: {}, pairs: 1, missingMinutes: 1440, requests: 15, seconds: 4, downloadBytes: 82_080, savedBytes: 0 };
  await page.route('**/api/replay/estimate', (route) => route.fulfill({ json: plan }));
  const loads: { pairs: string[] }[] = [];
  await page.route('**/api/replay/load', (route) => {
    loads.push(route.request().postDataJSON());
    return route.fulfill({ json: {} });
  });
  await page.goto('/');
  await page.getByRole('button', { name: 'Replay data', exact: true }).click();
  const pairs = page.getByTestId('replay-pairs');
  await expect(pairs.getByRole('button', { name: 'ETH', exact: true })).toBeDisabled();
  await pairs.getByRole('button', { name: 'BTC', exact: true }).click();
  await pairs.getByRole('button', { name: 'SOL', exact: true }).click();
  await expect(page.getByTestId('replay-estimate')).toContainText('for one pair');
  await page.getByRole('button', { name: 'Download and load' }).click();
  await expect.poll(() => loads.at(-1)?.pairs).toEqual(['ETHUSDT', 'SOLUSDT']);
});
