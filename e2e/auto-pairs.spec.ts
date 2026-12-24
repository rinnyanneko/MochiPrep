import { expect, test, type Page, type Route } from '@playwright/test';
import { seed } from './seed';

// Sorts after agents.spec, which counts the accounts. The e2e backend is offline, so it can neither
// scan nor hold an agent on AUTO: what it would answer is stubbed, except where it says no.

const LISTS = [
  { exchange: 'okx', name: 'OKX', symbols: ['BTCUSDT', 'ETHUSDT', 'SUIUSDT'], agentAdded: ['SUIUSDT'] },
  { exchange: 'bybit', name: 'Bybit', symbols: ['BTCUSDT'], noAutoPairs: 'OLD_PLUGIN' },
];
const stubLists = async (page: Page) => {
  await page.route('**/api/instruments/lists', (route) => route.fulfill({ json: LISTS }));
  // As the core does: without the owner's own pairs.
  await page.route('**/api/instruments/available', (route) => route.fulfill({ json: ['DOGEUSDT', 'SUIUSDT'].map((symbol) => ({ symbol })) }));
};

const agent = {
  id: 'auto-1', name: 'Scout Mochi', providerId: 'p1', model: 'momentum', symbol: 'SUIUSDT', symbols: ['SUIUSDT', 'ETHUSDT'], timeframe: '15m', strategy: '',
  accountId: 'live-paper', risk: { maxLeverage: 3, maxRiskPerTradePct: 1, maxDailyLossPct: 3, maxOpenPositions: 2, maxQuoteAgeSec: 30, maxNotional: 1000, requireStopLoss: true },
  intervalSec: 900, executionMode: 'SIGNAL', useNews: true, allowTrailingStop: false, status: 'IDLE', running: false, nextRunAt: null, lastRunAt: null, statusDetail: null,
  consecutiveErrors: 0, isDemo: false, createdAt: 1,
  autoPairs: { maxPairs: 3, scanHours: 12, exclude: ['DOGEUSDT'], nextScanAt: null, failures: 0, leaving: [], problem: null },
};
/** What the backend answers, read once: a stub that asked it on each request could still be asking when the test ends. */
const read = async (page: Page, path: string) => {
  const { token } = (await (await page.request.get('/api/session')).json()) as { token: string };
  return (await (await page.request.get(`/api${path}`, { headers: { Authorization: `Bearer ${token}` } })).json()) as Record<string, unknown>[];
};
/** An AUTO agent on a live paper account, beside a Demo account, on the page's Live view. */
const stubAgent = async (page: Page) => {
  const real = await read(page, '/accounts');
  const live = (id: string, name: string, venue: string) => ({ ...real[0], id, name, venue, source: 'LIVE', liveLimits: null });
  const accounts = [...real, live('live-paper', 'Scout account', 'PAPER'), live('live-demo', 'Demo account', 'OKX_DEMO')];
  await page.route('**/api/accounts', (route) => (route.request().method() === 'GET' ? route.fulfill({ json: accounts }) : route.fallback()));
  await page.route('**/api/agents', (route) => (route.request().method() === 'GET' ? route.fulfill({ json: [agent] }) : route.fallback()));
};
/** What the core answers for one scan and one decision of that agent. */
const cost = { latencyMs: 40, inputTokens: 900, outputTokens: 80, estimatedCost: '0.01' };
const scan = (id: string, ts: number, patch: object = {}) => ({
  id, agentId: 'auto-1', ts, trigger: 'SCHEDULE', outcome: 'PICKED', detail: null, market: 288, passed: 33, looked: 24, maxPairs: 3,
  changes: [{ symbol: 'SUIUSDT', change: 'ADDED', reason: '1h breakout' }, { symbol: 'SOLUSDT', change: 'LEAVING', reason: 'Not picked' }],
  nextScanAt: null, providerKind: 'OPENAI', model: 'momentum', rawResponse: '{"pairs":[]}', ...cost, ...patch,
});
const decision = (ts: number) => ({
  id: 'd1', agentId: 'auto-1', agentName: 'Scout Mochi', accountId: 'live-paper', source: 'LIVE', venue: 'PAPER', ts, trigger: 'SCHEDULE',
  providerKind: 'OPENAI', model: 'momentum', symbol: 'SUIUSDT', timeframe: '15m', snapshot: null, indicators: null, decision: null, rawResponse: null,
  validationError: null, risk: null, outcome: 'HOLD', outcomeDetail: 'Nothing to do', news: null, newsError: null, signalExpiresAt: null, orderId: null,
  fillIds: [], isMock: false, ...cost,
});
const openLive = async (page: Page) => {
  await page.goto('/');
  await page.getByRole('group', { name: 'Data source' }).getByRole('button', { name: 'Live OKX' }).click();
  await page.getByRole('button', { name: 'AI', exact: true }).click();
};

test('AUTO is offered only where it can work', async ({ page, request }) => {
  await seed(request);
  await page.goto('/');
  await page.getByRole('button', { name: 'AI', exact: true }).click();
  await page.getByRole('button', { name: 'New agent' }).click();
  const auto = page.getByRole('dialog').getByRole('button', { name: 'AUTO', exact: true });
  await expect(auto).toBeDisabled();
  await expect(auto).toHaveAttribute('title', 'AUTO does not work in the replay, which holds only the pairs you chose.');
  await openLive(page);
  await page.getByRole('button', { name: 'New agent' }).first().click();
  await expect(auto).toHaveAttribute('title', 'AUTO needs live market data, which is turned off.');
  await expect(auto).toBeDisabled();
});

test('a new agent on AUTO is saved with its settings and no pairs', async ({ page, request }) => {
  await seed(request);
  await stubLists(page);
  const sent: { url: string; body: Record<string, unknown> }[] = [];
  await page.route(/\/api\/(accounts|agents)$/, (route) => {
    if (route.request().method() !== 'POST') return route.fallback();
    sent.push({ url: new URL(route.request().url()).pathname, body: route.request().postDataJSON() });
    return route.fulfill({ json: { id: 'live-new' } });
  });
  await openLive(page);
  await page.getByRole('button', { name: 'New agent' }).first().click();
  const form = page.getByRole('dialog');
  await form.getByPlaceholder('Careful Kinako').fill('Scout Mochi');
  await form.getByLabel('AI provider').selectOption({ label: 'E2E model' });
  const auto = form.getByRole('button', { name: 'AUTO', exact: true });
  await auto.press('Space');
  await expect(auto).toHaveAttribute('aria-pressed', 'true');
  await expect(auto).toBeFocused();
  await expect(form.getByText('Pairs (chosen by the agent)')).toBeVisible();
  await expect(form.getByRole('button', { name: 'BTC', exact: true })).toHaveCount(0);
  await expect(form.getByLabel('At most')).toHaveValue('5');
  await expect(form.getByLabel('Look again every')).toHaveValue('4');
  await form.getByLabel('At most').selectOption('3');
  await form.getByLabel('Look again every').selectOption('12');
  const never = form.getByLabel('Pair never to choose');
  await never.fill('dgoe');
  await never.press('Enter');
  await expect(form.getByText('OKX does not list DGOEUSDT.')).toBeVisible();
  for (const pair of ['btc', 'doge']) {
    await never.fill(pair);
    await never.press('Enter');
  }
  await expect(form.getByTestId('never-choose')).toHaveText('BTCUSDTDOGEUSDT');

  // Off and on again: the pairs are back as they were picked, and so are the settings.
  await auto.press('Space');
  await expect(auto).toBeFocused();
  await expect(form.getByRole('button', { name: 'BTC', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await auto.click();
  await expect(form.getByLabel('At most')).toHaveValue('3');
  await expect(form.getByTestId('never-choose')).toHaveText('BTCUSDTDOGEUSDT');
  await form.getByRole('button', { name: 'Create agent' }).click();
  await expect(form).toHaveCount(0);
  expect(sent.map((s) => s.url)).toEqual(['/api/accounts', '/api/agents']);
  expect(sent[1]!.body).toMatchObject({ accountId: 'live-new', symbols: [], autoPairs: { maxPairs: 3, scanHours: 12, exclude: ['BTCUSDT', 'DOGEUSDT'] } });
});

test('AUTO waits for the pair lists, so no account is made for an agent that may be refused', async ({ page, request }) => {
  await seed(request);
  await stubLists(page);
  let broken = true;
  await page.route('**/api/instruments/lists', (route) => (broken ? route.fulfill({ status: 500, json: { error: 'Lists are out' } }) : route.fallback()));
  const made: string[] = [];
  await page.route(/\/api\/(accounts|agents)$/, (route) => {
    if (route.request().method() !== 'POST') return route.fallback();
    made.push(route.request().url());
    return route.fulfill({ json: { id: 'live-new' } });
  });
  await openLive(page);
  await page.getByRole('button', { name: 'New agent' }).first().click();
  const form = page.getByRole('dialog');
  await form.getByPlaceholder('Careful Kinako').fill('Scout Mochi');
  await form.getByLabel('AI provider').selectOption({ label: 'E2E model' });
  const create = form.getByRole('button', { name: 'Create agent' });
  await expect(create).toBeEnabled();
  await form.getByRole('button', { name: 'AUTO', exact: true }).click();
  await expect(create).toBeDisabled();
  await expect(form.getByText('Lists are out')).toBeVisible();
  expect(made).toEqual([]);
  broken = false;
  await form.getByRole('button', { name: 'Retry' }).click();
  await expect(create).toBeEnabled();
  await expect(form.getByText('Lists are out')).toHaveCount(0);
});

test('a pair to leave out is taken only once the exchange has said what it lists', async ({ page, request }) => {
  await seed(request);
  await stubLists(page);
  let broken = true;
  await page.route('**/api/instruments/available', (route) => (broken ? route.fulfill({ status: 400, json: { error: 'The exchange is out' } }) : route.fallback()));
  await openLive(page);
  await page.getByRole('button', { name: 'New agent' }).first().click();
  const form = page.getByRole('dialog');
  await form.getByRole('button', { name: 'AUTO', exact: true }).click();
  const never = form.getByLabel('Pair never to choose');
  const add = form.getByRole('button', { name: 'Add pair' });
  await never.fill('doge/usdt');
  await expect(form.getByText('The exchange is out')).toBeVisible();
  await expect(add).toBeDisabled();
  await never.press('Enter');
  await expect(form.getByTestId('never-choose')).toHaveCount(0);
  broken = false;
  await form.getByRole('button', { name: 'Retry' }).click();
  await add.click();
  await expect(form.getByText('OKX does not list DOGE/USDT.')).toBeVisible();
  await never.fill('doge');
  await add.click();
  await expect(form.getByTestId('never-choose')).toHaveText('DOGEUSDT');
});

test('an edit keeps AUTO, and an account that cannot do it turns it off and says so', async ({ page, request }) => {
  await seed(request);
  await stubLists(page);
  await stubAgent(page);
  const saved: Record<string, unknown>[] = [];
  await page.route('**/api/agents/auto-1', (route) => {
    saved.push(route.request().postDataJSON());
    return route.fulfill({ json: agent });
  });
  await openLive(page);
  await page.getByRole('button', { name: 'Edit Scout Mochi' }).click();
  const form = page.getByRole('dialog');
  await form.getByPlaceholder('Careful Kinako').fill('Scout Daifuku');
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toHaveCount(0);
  expect(saved[0]).toMatchObject({ name: 'Scout Daifuku', autoPairs: { maxPairs: 3, scanHours: 12, exclude: ['DOGEUSDT'] } });
  // The state of its scans is not the owner's to send.
  expect(Object.keys(saved[0]!.autoPairs as object)).toHaveLength(3);

  await page.getByRole('button', { name: 'Edit Scout Mochi' }).click();
  await form.getByLabel('Paper account').selectOption('live-demo');
  await expect(form.getByTestId('auto-off')).toHaveText('AUTO is off: AUTO works only on live paper accounts for now.');
  await expect(form.getByRole('button', { name: 'AUTO', exact: true })).toBeDisabled();
  // Its pairs are the owner's to change from here, and one is needed.
  for (const pair of ['SUI', 'ETH']) await form.getByRole('button', { name: pair, exact: true }).click();
  await expect(form.getByRole('button', { name: 'Save' })).toBeDisabled();
  await form.getByRole('button', { name: 'BTC', exact: true }).click();
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toHaveCount(0);
  expect(saved[1]).toMatchObject({ accountId: 'live-demo', symbols: ['BTCUSDT'] });
  expect(saved[1]).not.toHaveProperty('autoPairs');
});

test('a pair an agent added is marked in Settings', async ({ page }) => {
  await stubLists(page);
  const [first] = await read(page, '/instruments');
  const instruments = ['BTCUSDT', 'ETHUSDT', 'SUIUSDT'].map((symbol) => ({ ...first, symbol }));
  await page.route('**/api/instruments', (route) => route.fulfill({ json: instruments }));
  await page.goto('/#settings');
  await page.getByRole('tab', { name: 'Exchanges' }).click();
  const list = page.getByTestId('pair-list');
  await expect(list).toContainText('SUIUSDT');
  await expect(list.getByText('AUTO', { exact: true })).toHaveCount(1);
  await expect(list.getByTitle(/^Added by an agent\./)).toHaveText('AUTO');
  await expect(list).toHaveText('CryptoBTCUSDTETHUSDTSUIUSDTAUTO');
});

test('a scan is an entry among the decisions', async ({ page, request }) => {
  await seed(request);
  await stubLists(page);
  await stubAgent(page);
  const at = Date.now() - 3_600_000;
  const scans = [scan('s2', at + 2_000), scan('s1', at, { outcome: 'NO_PAIRS', changes: [] })];
  await page.route('**/api/decisions?agentId=auto-1**', (route) => route.fulfill({ json: [decision(at + 1_000)] }));
  await page.route('**/api/agents/auto-1/scans', (route) => route.fulfill({ json: scans }));
  let asked = 0;
  await page.route('**/api/agents/auto-1/scan', (route) => {
    asked += 1;
    scans.unshift(scan('s3', at + 3_000, { trigger: 'SCAN_NOW', changes: [{ symbol: 'DOGEUSDT', change: 'ADDED', reason: 'volume spike' }] }));
    return route.fulfill({ json: scans[0] });
  });
  await openLive(page);
  const rows = page.getByTestId(/^(scan|decision)-row$/);
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText('AUTO');
  await expect(rows.nth(0)).toContainText('Pairs chosen');
  await expect(rows.nth(1)).toContainText('Nothing to do');
  await expect(rows.nth(2)).toContainText('No suitable pairs');
  await rows.nth(1).click();
  await expect(page.getByTestId('scan-detail')).toHaveCount(0);
  await rows.nth(2).click();
  const detail = page.getByTestId('scan-detail');
  await expect(detail).toContainText('288 pairs → 24 looked at → 0 picked');
  await rows.nth(0).click();
  await expect(detail).toContainText('1h breakout');
  await expect(detail).toContainText('Not picked. Leaves once nothing is open on it.');

  await rows.nth(2).click();
  await detail.getByRole('button', { name: 'Scan now' }).click();
  await expect(detail).toContainText('volume spike');
  await expect(rows.nth(0)).toContainText('DOGEUSDT');
  expect(asked).toBe(1);
});

test("another agent's scans never show under this one, and long texts from outside stay inside the page", async ({ page, request }) => {
  const long = 'x'.repeat(200);
  await seed(request);
  await stubLists(page);
  await stubAgent(page);
  await page.route('**/api/agents', (route) => (route.request().method() === 'GET' ? route.fulfill({ json: [{ ...agent, autoPairs: { ...agent.autoPairs, problem: long } }, { ...agent, id: 'auto-2', name: 'Slow Mochi', statusDetail: long }] }) : route.fallback()));
  await page.route('**/api/decisions?agentId=auto-**', (route) => route.fulfill({ json: [] }));
  const one = {
    id: 's1', agentId: 'auto-1', ts: Date.now() - 1_000, trigger: 'RUN_ONCE', outcome: 'PICKED', detail: null, market: 288, passed: 33, looked: 24, maxPairs: 3,
    changes: [{ symbol: 'SUIUSDT', change: 'ADDED', reason: long }, { symbol: long, change: 'SKIPPED', reason: 'It was not offered this pair' }], nextScanAt: null, providerKind: 'OPENAI', model: 'momentum', rawResponse: null,
    latencyMs: 40, inputTokens: 900, outputTokens: 80, estimatedCost: null,
  };
  await page.route('**/api/agents/auto-1/scans', (route) => route.fulfill({ json: [one] }));
  let answer = () => {};
  const asked = new Promise<void>((resolve) => { answer = resolve; });
  await page.route('**/api/agents/auto-2/scans', async (route) => {
    await asked;
    return route.fulfill({ json: [] });
  });
  await openLive(page);
  const card = (name: string) => page.getByText(name, { exact: true }).first();
  await card('Scout Mochi').click();
  await expect(page.getByTestId('scan-row')).toHaveCount(1);
  await expect(page.getByTestId('scan-detail')).toContainText(long);
  await page.setViewportSize({ width: 375, height: 812 });
  // What scrolls is `main`, and the detail's card.
  const wider = (selector: string) => page.evaluate((s) => { const e = document.querySelector(s)!; return e.scrollWidth - e.clientWidth; }, selector);
  expect(await wider('main')).toBe(0);
  expect(await wider(':has(> [data-testid="scan-detail"])')).toBe(0);
  await page.setViewportSize({ width: 1440, height: 900 });

  await card('Slow Mochi').click();
  await expect(page.getByTestId('scan-row')).toHaveCount(0);
  await expect(page.getByTestId('scan-detail')).toHaveCount(0);
  answer();
  await expect(page.getByText('No decisions yet. The first cycle chooses the pairs.')).toBeVisible();
});

test('decisions stay in view when the scans cannot be read, and either can be read again', async ({ page, request }) => {
  await seed(request);
  await stubLists(page);
  await stubAgent(page);
  const at = Date.now() - 3_600_000;
  let broken = '';
  const answer = (name: string, json: object[]) => (route: Route) =>
    broken === name ? route.fulfill({ status: 500, json: { error: 'Out of order' } }) : route.fulfill({ json });
  await page.route('**/api/decisions?agentId=auto-1**', answer('decisions', [decision(at + 1_000)]));
  await page.route('**/api/agents/auto-1/scans', answer('scans', [scan('s1', at)]));
  broken = 'scans';
  await openLive(page);
  await expect(page.getByTestId('decision-row')).toHaveCount(1);
  await expect(page.getByText('Pair scans could not be loaded: Out of order')).toBeVisible();
  broken = '';
  await page.getByRole('button', { name: 'Retry' }).click();
  await expect(page.getByTestId('scan-row')).toHaveCount(1);
  await expect(page.getByText('Out of order')).toHaveCount(0);

  broken = 'decisions';
  await openLive(page);
  await expect(page.getByText('Decisions could not be loaded: Out of order')).toBeVisible();
  broken = '';
  await page.getByRole('button', { name: 'Retry' }).click();
  await expect(page.getByTestId('decision-row')).toHaveCount(1);
});
