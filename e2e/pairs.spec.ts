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
test('the replay downloads only the ticked pairs, each from its own exchange', async ({ page }) => {
  const day = 86_400_000;
  const latest = Math.floor(Date.now() / day) * day;
  const okx = (symbol: string) => ({ exchange: 'okx', symbol });
  await page.route('**/api/instruments/lists', (route) => route.fulfill({
    json: [{ exchange: 'okx', name: 'OKX', symbols: ['BTCUSDT', 'ETHUSDT', 'SOLUSDT'] }, { exchange: 'bybit', name: 'Bybit', symbols: ['BTCUSDT', 'SUIUSDT'] }],
  }));
  await page.route('**/api/replay/data', (route) => route.fulfill({
    json: {
      history: true, loaded: null, chosen: null, chosenReady: false, latest, maxDays: 90, warmupDays: 4, bytesPerBar: 57,
      pairs: [okx('BTCUSDT'), okx('ETHUSDT')], requiredPairs: [okx('ETHUSDT')], maxPairs: 20,
      saved: [{ start: latest - 9 * day, end: latest - 2 * day, pairs: [okx('BTCUSDT'), { exchange: 'bybit', symbol: 'BTCUSDT' }], complete: true, bytes: 900_000, inUse: false }],
    },
  }));
  const plan = { span: {}, range: {}, pairs: 1, exchanges: ['okx'], missingMinutes: 1440, requests: 15, seconds: 4, downloadBytes: 82_080, savedBytes: 0 };
  await page.route('**/api/replay/estimate', (route) => route.fulfill({ json: plan }));
  const loads: { pairs: { exchange: string; symbol: string }[] }[] = [];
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
  await expect(page.getByTestId('replay-estimate')).toContainText('for one pair from OKX');
  await expect(page.getByTestId('saved-range')).toContainText('OKX: BTC · Bybit: BTC');
  // The owner picks what is downloaded: no agent chooses here.
  await expect(pairs.getByRole('button', { name: 'BTC', exact: true })).toBeVisible();
  await expect(pairs.getByRole('button', { name: 'AUTO', exact: true })).toHaveCount(0);
  // Bybit's list replaces OKX's in the picker; OKX's picks stay, named below it.
  await page.getByLabel('Replay exchange').selectOption('bybit');
  await expect(pairs.getByRole('button', { name: 'SOL', exact: true })).toHaveCount(0);
  await pairs.getByRole('button', { name: 'SUI', exact: true }).click();
  await expect(page.getByTestId('replay-pairs-elsewhere')).toHaveText('Also replays ETH, SOL.');
  await page.getByRole('button', { name: 'Download and load' }).click();
  await expect.poll(() => loads.at(-1)?.pairs).toEqual([okx('ETHUSDT'), okx('SOLUSDT'), { exchange: 'bybit', symbol: 'SUIUSDT' }]);
});

// The e2e backend has no Bybit plugin, so its answers are stubbed.
test('each exchange has its own pair list, and a paper account is made on one', async ({ page }) => {
  const spec = (symbol: string) => ({
    symbol, baseCurrency: symbol.replace('USDT', ''), quoteCurrency: 'USDT', marketType: 'CRYPTO_PERP', contractType: 'LINEAR', contractValue: '1', venueInstId: symbol, venueContractValue: '1',
    venueLotSize: '0.001', priceTick: '0.1', quantityStep: '0.001', minQuantity: '0.001', maxLeverage: 50, maintenanceMarginRate: '0.005', fundingIntervalHours: 8,
    ...(symbol === 'TSLAUSDT' ? { assetKind: 'EQUITY' } : {}),
  });
  const bybit = ['BTCUSDT', 'ETHUSDT', 'TSLAUSDT'];
  const sent: { method: string; url: string; body: unknown }[] = [];
  await page.route('**/api/instruments/lists', (route) => route.fulfill({
    json: [{ exchange: 'okx', name: 'OKX', symbols: ['BTCUSDT', 'SOLUSDT'] }, { exchange: 'bybit', name: 'Bybit', symbols: bybit }],
  }));
  await page.route(/\/api\/instruments(\/[A-Za-z]+)?\?exchange=bybit/, (route) => {
    const request = route.request();
    if (request.method() !== 'GET') {
      sent.push({ method: request.method(), url: new URL(request.url()).pathname, body: request.postDataJSON() });
      return route.fulfill({ json: request.method() === 'POST' ? spec('SUIUSDT') : { ok: true } });
    }
    if (request.url().includes('/available')) return route.fulfill({ json: [spec('SUIUSDT')] });
    return route.fulfill({ json: request.url().includes('/pending') ? [] : bybit.map(spec) });
  });
  await page.route('**/api/accounts', (route) => {
    if (route.request().method() !== 'POST') return route.fallback();
    sent.push({ method: 'POST', url: '/api/accounts', body: route.request().postDataJSON() });
    return route.fulfill({ status: 400, json: { error: 'stubbed' } });
  });

  await page.goto('/#settings');
  await page.getByRole('tab', { name: 'Exchanges' }).click();
  const list = page.getByTestId('pair-list');
  await expect(list).toContainText('SOLUSDT');
  await page.getByRole('group', { name: 'Exchange', exact: true }).getByRole('button', { name: 'Bybit' }).click();
  await expect(list).not.toContainText('SOLUSDT');
  await expect(list).toContainText('ETHUSDT');
  // A stock is listed apart from the crypto pairs.
  await expect(list.getByRole('group', { name: 'Stocks and ETFs' })).toHaveText(/TSLAUSDT/);
  await expect(list.getByRole('group', { name: 'Crypto' })).not.toContainText('TSLAUSDT');
  await page.getByLabel('Pair to add').fill('sui');
  await page.getByRole('button', { name: 'Add pair' }).click();
  await expect(page.getByText('SUIUSDT added, up to 50x on Bybit.')).toBeVisible();
  await list.getByRole('button', { name: 'Remove ETHUSDT' }).click();
  await expect.poll(() => sent).toEqual([
    { method: 'POST', url: '/api/instruments', body: { symbol: 'SUIUSDT' } },
    { method: 'DELETE', url: '/api/instruments/ETHUSDT', body: null },
  ]);

  await page.getByRole('group', { name: 'Data source' }).getByRole('button', { name: 'Live OKX' }).click();
  await page.getByRole('button', { name: TRADING_NAV }).click();
  await page.getByRole('button', { name: 'New account' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('Exchange').selectOption('bybit');
  await expect(dialog).toContainText('Trades against live Bybit prices');
  await dialog.getByPlaceholder('My paper account').fill('On Bybit');
  await dialog.getByRole('button', { name: 'Create' }).click();
  await expect.poll(() => sent.at(-1)?.body).toEqual({ name: 'On Bybit', source: 'LIVE', initialBalance: '10000', exchange: 'bybit' });
});

// The same symbol can name another coin on another exchange, so one account's headlines must never
// stay in view under another's while those load or fail. Both accounts are stubbed.
test('news never shows another exchange\'s headlines', async ({ page, request }) => {
  await seed(request);
  await page.route('**/api/accounts', async (route) => {
    if (route.request().method() !== 'GET') return route.fallback();
    const real = (await (await route.fetch()).json()) as Record<string, unknown>[];
    const paper = (id: string, name: string, marketExchange?: string) => ({ ...real[0], id, name, source: 'LIVE', venue: 'PAPER', marketExchange });
    return route.fulfill({ json: [...real, paper('news-okx', 'News OKX'), paper('news-bybit', 'News Bybit', 'bybit')] });
  });
  await page.route('**/api/accounts/news-*/**', (route) => route.fulfill({ json: [] }));
  await page.route('**/api/news?**', (route) => {
    if (route.request().url().includes('exchange=bybit')) return route.fulfill({ status: 400, json: { error: 'Bybit news failed' } });
    return route.fulfill({ json: { items: [{ id: 'n1', source: 'Wire', title: 'OKX coin headline', url: '', publishedAt: Date.now() }], error: null } });
  });
  await page.goto('/');
  await page.getByRole('group', { name: 'Data source' }).getByRole('button', { name: 'Live OKX' }).click();
  await page.getByRole('button', { name: TRADING_NAV }).click();
  const news = page.getByTestId('news-panel');
  await page.getByLabel('Paper account').selectOption({ label: 'News OKX' });
  await page.getByRole('tab', { name: 'News' }).click();
  await expect(news).toContainText('OKX coin headline');
  await page.getByLabel('Paper account').selectOption({ label: 'News Bybit (Bybit paper)' });
  await expect(news).toContainText('Bybit news failed');
  await expect(news).not.toContainText('OKX coin headline');
});

// An old plugin leaves out pairs its exchange has, so a newer one is offered where pairs are added.
test('an official plugin with a newer version is updated after a warning', async ({ page }) => {
  let version = '0.2.0';
  const asked: unknown[] = [];
  await page.route('**/api/exchange-plugins', (route) => route.fulfill({
    json: {
      installed: [{ id: 'okx', name: 'OKX', version, official: true, keyId: 'AAAA111122223333', publisherKey: 'key', state: 'running', ...(version === '0.2.0' ? { update: { version: '0.2.2' } } : {}) }],
      needed: [], catalog: { available: [{ id: 'okx', name: 'OKX', version: '0.2.2' }] },
    },
  }));
  await page.route('**/api/exchange-plugins/install', (route) => {
    asked.push(route.request().postDataJSON());
    version = '0.2.2';
    return route.fulfill({ json: { installed: {} } });
  });
  await page.goto('/#settings');
  await page.getByRole('tab', { name: 'Exchanges' }).click();
  await expect(page.getByTestId('pairs-plugin-update')).toContainText('Version 0.2.2 is available');
  await page.getByTestId('plugin-row').getByRole('button', { name: 'Update to 0.2.2' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByTestId('update-warning')).toContainText('disarms and disconnects every OKX account');
  expect(asked).toEqual([]);
  await dialog.getByRole('button', { name: 'Update to 0.2.2' }).click();
  await expect(dialog).toBeHidden();
  expect(asked).toEqual([{ id: 'okx', version: '0.2.2', replaces: '0.2.0' }]);
  await expect(page.getByRole('button', { name: 'Update to 0.2.2' })).toBeHidden();
});
