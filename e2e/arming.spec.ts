import { expect, test, type Page } from '@playwright/test';

// The offline backend has no exchange account, so the page is given one here and the exchange
// routes are answered by the test. That the server refuses is tested beside the server, in
// crates/mochi-server/tests/okx_runtime.rs; this is what the owner sees of it.

const PHRASE = 'TRADE REAL MONEY';
const limits = { maxLeverage: 3, maxRiskPerTradePct: 0.5, maxDailyLossPct: 2, maxOpenPositions: 2, requireStopLoss: true, maxQuoteAgeSec: 10, maxNotional: 100 };
const connected = {
  accountId: 'a1', name: 'Main', venue: 'OKX_LIVE', connected: true, saved: false, armed: false, healthy: true, lastSyncAt: null, error: null,
  limits, plugin: { state: 'running' }, sessionId: 's1',
};
const { sessionId: _none, ...disconnected } = { ...connected, connected: false, healthy: false };

/** Opens Settings > Exchanges on one account; what `account.now` holds is what the backend reports. */
async function openWith(page: Page, status: object) {
  const account = { now: status };
  await page.route('**/api/exchange/status', (route) => route.fulfill({ json: [account.now] }));
  await page.route('**/api/exchange-plugins', (route) =>
    route.fulfill({
      json: {
        installed: [{ id: 'okx', name: 'OKX', version: '1.0.0', official: true, keyId: 'K', publisherKey: 'k', state: 'running' }],
        needed: [],
        catalog: { available: [] },
      },
    }),
  );
  await page.goto('/#settings/exchanges');
  await expect(page.getByTestId('exchange-row')).toBeVisible();
  return account;
}

test('an account connected again while the arm dialog is open is armed only on its new ceilings', async ({ page }) => {
  const account = await openWith(page, connected);
  const sent: unknown[] = [];
  await page.route('**/api/exchange/okx/a1/arm', async (route) => {
    sent.push(route.request().postDataJSON());
    if (sent.length > 1) return route.fulfill({ json: { ok: true } });
    // Another window reconnected it just before this arrived.
    account.now = { ...connected, sessionId: 's2', limits: { ...limits, maxNotional: 90_000 } };
    return route.fulfill({ status: 409, json: { error: 'Connected again meanwhile' } });
  });

  await page.getByTestId('exchange-row').getByRole('button', { name: 'Arm', exact: true }).click();
  const dialog = page.getByRole('dialog');
  const phrase = dialog.getByLabel('Arm confirmation');
  const arm = dialog.getByRole('button', { name: 'Arm real orders' });
  await expect(dialog).toContainText('Up to 100 USDT per order');
  await expect(dialog.getByTestId('arm-changed')).toHaveCount(0);
  await phrase.fill(PHRASE);
  await arm.click();

  await expect(dialog.getByTestId('arm-changed')).toBeVisible();
  await expect(dialog).toContainText('Up to 90000 USDT per order');
  await expect(phrase).toHaveValue('');
  await expect(arm).toBeDisabled();
  await expect(page.getByText('Connected again meanwhile')).toBeVisible();

  await phrase.fill(PHRASE);
  await arm.click();
  await expect(dialog).toHaveCount(0);
  expect(sent).toEqual([
    { confirmation: PHRASE, sessionId: 's1' },
    { confirmation: PHRASE, sessionId: 's2' },
  ]);
});

test('Reconnect names the account it was opened for, and Connect names none', async ({ page }) => {
  await openWith(page, disconnected);
  const sent: Record<string, unknown>[] = [];
  await page.route('**/api/exchange/okx/connect', (route) => {
    sent.push(route.request().postDataJSON() as Record<string, unknown>);
    return route.fulfill({ status: 400, json: { error: 'Another account' } });
  });
  const dialog = page.getByRole('dialog');
  const submit = async () => {
    for (const field of ['API key', 'Secret key', 'Passphrase']) await dialog.getByLabel(field, { exact: true }).fill('test-value');
    await dialog.getByRole('button', { name: 'Verify and connect' }).click();
    // A refusal leaves the dialog open, to enter the right key.
    await expect(page.getByText('Another account').first()).toBeVisible();
    await expect(dialog).toBeVisible();
    await dialog.getByRole('button', { name: 'Cancel' }).click();
  };

  await page.getByTestId('exchange-row').getByRole('button', { name: 'Reconnect' }).click();
  await submit();
  await page.getByRole('button', { name: 'Connect OKX' }).click();
  await dialog.getByLabel('Account name').fill('Second');
  await submit();
  expect(sent.map((body) => body.accountId)).toEqual(['a1', undefined]);
});
