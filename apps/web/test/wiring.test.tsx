import type { ReactNode } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_ACCOUNT_CONFIG, DEFAULT_LIVE_LIMITS, DEFAULT_RISK_SETTINGS, type Agent, type ExchangeStatus } from '@mochiprep/shared';
import { ArmDialog, StatusRow, connectTargets, phraseFor, postArm, postConnect, reconnectTarget, type ConnectTarget } from '../src/components/ExchangeCard';
import { PositionsTable } from '../src/components/trading';
import { AgentForm } from '../src/pages/Agents';
import { api } from '../src/lib/api';
import { exchangeNames, venueSuffix } from '../src/lib/venue';
import { marketExchangeOf, useApp, type AccountView } from '../src/store';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});
// A dialog renders into a portal, which a server render leaves out.
vi.mock('../src/components/ui', async (original) => ({
  ...(await original<typeof import('../src/components/ui')>()),
  Dialog: ({ open, children }: { open: boolean; children: ReactNode }) => (open ? children : null),
}));

const noop = () => undefined;
// A server render reads the store's initial state, not what setState changed after it, so a test
// that renders sets that state in place and puts it back afterwards.
const seed = (patch: Partial<ReturnType<typeof useApp.getState>>) => Object.assign(useApp.getInitialState(), patch);
const initial = { accounts: useApp.getInitialState().accounts, source: useApp.getInitialState().source, exchange: useApp.getInitialState().exchange };
const unseed = () => seed(initial);
const bybit: ConnectTarget = {
  id: 'bybit',
  name: 'Bybit',
  connect: {
    environments: ['demo', 'live'],
    credentialFields: [
      { name: 'api_key', label: 'API key', secret: true },
      { name: 'secret_key', label: 'Secret key', secret: true },
    ],
    trailingStop: false,
  },
};
const okx: ConnectTarget = { id: 'okx', name: 'OKX' };
const status = (venue: ExchangeStatus['venue']): ExchangeStatus => ({
  accountId: 'a1',
  name: 'Main',
  venue,
  connected: false,
  saved: true,
  armed: false,
  healthy: false,
  lastSyncAt: null,
  error: null,
  limits: DEFAULT_LIVE_LIMITS,
  plugin: { state: 'running' },
});
const account = (venue: AccountView['venue'], id = 'a1'): AccountView => ({
  id,
  name: 'Main',
  source: 'LIVE',
  venue,
  exchangeUid: null,
  liveLimits: null,
  isDemo: venue.endsWith('_DEMO'),
  initialBalance: '0',
  walletBalance: '0',
  usedMargin: '0',
  realizedPnl: '0',
  feesPaid: '0',
  fundingPaid: '0',
  config: DEFAULT_ACCOUNT_CONFIG,
  createdAt: 0,
  balance: {
    accountId: id,
    initialBalance: '0',
    walletBalance: '0',
    availableBalance: '0',
    usedMargin: '0',
    orderMargin: '0',
    equity: '0',
    realizedPnl: '0',
    unrealizedPnl: '0',
    feesPaid: '0',
    fundingPaid: '0',
  },
});

describe('Reconnect before the plugin list is known', () => {
  it('opens no dialog for a Bybit row while the list loads, or when its plugin has no connect info', () => {
    // Loading: only OKX is a target, so Bybit has none and no OKX-shaped dialog can open.
    expect(reconnectTarget(status('BYBIT_DEMO'), connectTargets(null))).toBeNull();
    // A plugin without its manifest's connect info is not a target either.
    const list = { installed: [{ id: 'bybit', name: 'Bybit', version: '1', official: true, keyId: 'K', publisherKey: 'k', state: 'running' as const }], needed: [], catalog: { available: [] } };
    expect(connectTargets(list)).toEqual([]);
    expect(reconnectTarget(status('BYBIT_LIVE'), connectTargets(list))).toBeNull();
    // OKX keeps its Reconnect before the list loads; Bybit's is offered once the manifest is known.
    expect(reconnectTarget(status('OKX_DEMO'), connectTargets(null))).toEqual(okx);
    expect(reconnectTarget(status('BYBIT_DEMO'), [bybit])).toBe(bybit);
  });

  it('shows a disabled Reconnect for such a row, and the usual one otherwise', () => {
    const disabled = renderToStaticMarkup(<StatusRow status={status('BYBIT_DEMO')} onReconnect={noop} onArm={noop} reconnectReady={false} />);
    expect(disabled).toMatch(/<button[^>]*\sdisabled=""[^>]*>(?:(?!<\/button>).)*Reconnect/s);
    const ready = renderToStaticMarkup(<StatusRow status={status('OKX_DEMO')} onReconnect={noop} onArm={noop} />);
    // Only Reconnect is in question: Group is disabled here too, since no account is passed.
    expect(ready).not.toMatch(/<button[^>]*\sdisabled=""[^>]*>(?:(?!<\/button>).)*Reconnect/s);
    expect(ready).toContain('Reconnect');
  });
});

describe('Connect submit', () => {
  const post = vi.spyOn(api, 'post');
  afterEach(() => post.mockReset());
  const input = (values: Record<string, string>) => ({ name: 'Main', venue: 'BYBIT_DEMO' as const, values, limits: DEFAULT_RISK_SETTINGS, remember: false });

  it('posts the Bybit credentials under fields, by the manifest names', async () => {
    post.mockResolvedValue({});
    await postConnect(bybit, input({ api_key: 'k', secret_key: 's' }));
    expect(post).toHaveBeenCalledWith('/exchange/bybit/connect', {
      name: 'Main',
      environment: 'BYBIT_DEMO',
      fields: { api_key: 'k', secret_key: 's' },
      limits: DEFAULT_RISK_SETTINGS,
      remember: false,
    });
  });

  it('keeps the OKX legacy body: camelCase keys at the top level, no fields', async () => {
    post.mockResolvedValue({});
    await postConnect(okx, { ...input({ apiKey: 'k', secretKey: 's', passphrase: 'p' }), venue: 'OKX_DEMO' });
    expect(post).toHaveBeenCalledWith('/exchange/okx/connect', {
      name: 'Main',
      environment: 'OKX_DEMO',
      apiKey: 'k',
      secretKey: 's',
      passphrase: 'p',
      limits: DEFAULT_RISK_SETTINGS,
      remember: false,
    });
  });

  it('names the account a reconnect is for, on both bodies, and none on a first connect', async () => {
    post.mockResolvedValue({});
    const sent = () => JSON.parse(JSON.stringify(post.mock.lastCall![1])) as Record<string, unknown>;
    for (const target of [okx, bybit]) {
      await postConnect(target, { ...input({}), accountId: 'a1' });
      expect(sent().accountId).toBe('a1');
      await postConnect(target, input({}));
      expect(sent()).not.toHaveProperty('accountId');
    }
  });
});

describe('Arming', () => {
  const post = vi.spyOn(api, 'post');
  const get = vi.spyOn(api, 'get');
  afterEach(() => {
    post.mockReset();
    get.mockReset();
    useApp.setState({ exchange: [] });
    unseed();
  });
  const shown: ExchangeStatus = { ...status('OKX_LIVE'), connected: true, healthy: true, sessionId: 's1' };
  const now: ExchangeStatus = { ...shown, sessionId: 's2', limits: { ...DEFAULT_LIVE_LIMITS, maxNotional: 90_000 } };
  const CHANGED = 'data-testid="arm-changed"';

  it('names the session whose ceilings were shown', async () => {
    post.mockResolvedValue({ ok: true });
    expect(await postArm(shown, 'TRADE REAL MONEY')).toBeTruthy();
    expect(post).toHaveBeenCalledWith('/exchange/okx/a1/arm', { confirmation: 'TRADE REAL MONEY', sessionId: 's1' });
    expect(get).not.toHaveBeenCalled();
  });

  it('reads the account again when the server refuses, and still reports the refusal', async () => {
    post.mockRejectedValue(new Error('connected again'));
    get.mockResolvedValue([now]);
    await expect(postArm(shown, 'TRADE REAL MONEY')).rejects.toThrow('connected again');
    expect(get).toHaveBeenCalledWith('/exchange/status');
    expect(useApp.getState().exchange).toEqual([now]);
  });

  it('drops a phrase typed under the ceilings of another session', () => {
    const typed = { phrase: 'TRADE REAL MONEY', sessionId: 's1' };
    expect(phraseFor(typed, shown)).toBe('TRADE REAL MONEY');
    expect(phraseFor(typed, now)).toBe('');
    expect(phraseFor(typed, { ...now, sessionId: undefined })).toBe('');
  });

  it('shows the ceilings the account has now, not those from when it opened, and says so', () => {
    seed({ exchange: [now] });
    const changed = renderToStaticMarkup(<ArmDialog status={shown} onClose={noop} />);
    expect(changed).toContain('Up to 90000 USDT per order');
    expect(changed).toContain(CHANGED);
    seed({ exchange: [shown] });
    const same = renderToStaticMarkup(<ArmDialog status={shown} onClose={noop} />);
    expect(same).toContain('Up to 100 USDT per order');
    expect(same).not.toContain(CHANGED);
  });
});

describe('Agent form wiring', () => {
  const agent = (accountId: string) =>
    ({
      id: 'g1', name: 'Kinako', providerId: 'p', model: 'm', symbols: ['BTCUSDT'], timeframe: '15m', strategy: '', accountId,
      risk: DEFAULT_RISK_SETTINGS, intervalSec: 900, executionMode: 'SIGNAL', useNews: false, allowTrailingStop: true, running: false,
    }) as unknown as Agent;
  beforeEach(() => {
    seed({ source: 'LIVE', accounts: [account('BYBIT_DEMO'), account('OKX_DEMO', 'a2')] });
  });
  afterEach(unseed);

  it('passes trailing off to the settings for a Bybit account, and on for OKX', () => {
    const forBybit = renderToStaticMarkup(<AgentForm agent={agent('a1')} onClose={noop} />);
    expect(forBybit).not.toContain('Allow trailing stops');
    expect(forBybit).not.toContain('Trail instead of take profit');
    const forOkx = renderToStaticMarkup(<AgentForm agent={agent('a2')} onClose={noop} />);
    expect(forOkx).toContain('Allow trailing stops');
  });

  it('offers the staged exit on paper and OKX, and says where it works elsewhere', () => {
    const staged = (accountId: string) => ({ ...agent(accountId), risk: { ...DEFAULT_RISK_SETTINGS, stagedTrailingExit: { count: 2, exact: true } } }) as Agent;
    const box = (html: string) => /<input[^>]*data-testid="staged-exit"[^>]*>/.exec(html)![0];
    seed({ source: 'LIVE', accounts: [account('PAPER'), account('OKX_DEMO', 'a2'), account('OKX_LIVE', 'a3'), account('BYBIT_DEMO', 'a4')] });
    for (const id of ['a1', 'a2', 'a3']) {
      const html = renderToStaticMarkup(<AgentForm agent={staged(id)} onClose={noop} />);
      expect(box(html)).toContain('checked=""');
      expect(box(html)).not.toContain('disabled');
      expect(html).toContain('data-testid="staged-count"');
      // Only the real-money account is warned, and only while the setting is on.
      expect(html.includes('data-testid="untried-stages"')).toBe(id === 'a3');
    }
    expect(renderToStaticMarkup(<AgentForm agent={agent('a3')} onClose={noop} />)).not.toContain('data-testid="untried-stages"');
    const html = renderToStaticMarkup(<AgentForm agent={staged('a4')} onClose={noop} />);
    expect(box(html)).not.toContain('checked');
    expect(box(html)).toContain('disabled=""');
    expect(html).toContain('Works only on paper and OKX accounts for now');
    expect(html).not.toContain('data-testid="staged-count"');
    // The setting cannot be kept there, so the form says that saving drops it.
    const dropped = 'data-testid="stages-dropped"';
    expect(html).toContain(dropped);
    expect(renderToStaticMarkup(<AgentForm agent={agent('a4')} onClose={noop} />)).not.toContain(dropped);
    expect(renderToStaticMarkup(<AgentForm agent={staged('a3')} onClose={noop} />)).not.toContain(dropped);
  });

  it('keeps the picked pairs and says the list is not known while Bybit\'s list is unknown', () => {
    const html = renderToStaticMarkup(<AgentForm agent={agent('a1')} onClose={noop} />);
    expect(html).toContain('data-testid="pairs-unknown"');
    expect(html).toContain('BTC');
    expect(html).not.toContain('does not list');
    expect(html).not.toMatch(/<button[^>]*\sdisabled=""[^>]*>(?:(?!<\/button>).)*Save/s);
    expect(renderToStaticMarkup(<AgentForm agent={agent('a2')} onClose={noop} />)).not.toContain('pairs-unknown');
  });
});

describe('Exchange names in texts', () => {
  it('names the exchange, and leaves the OKX text as it was', () => {
    expect(exchangeNames(['PAPER'])).toBe('OKX');
    expect(exchangeNames([])).toBe('OKX');
    expect(exchangeNames([{ venue: 'PAPER', marketExchange: 'bybit' }, { venue: 'OKX_LIVE' }])).toBe('OKX and Bybit');
    expect(venueSuffix('PAPER', 'bybit')).toBe(' (Bybit paper)');
    // Its own exchange's prices: OKX, and paper made on it, use the shared ones.
    expect(marketExchangeOf({ venue: 'PAPER', marketExchange: 'bybit' })).toBe('bybit');
    expect(marketExchangeOf({ venue: 'BYBIT_LIVE' })).toBe('bybit');
    expect([marketExchangeOf({ venue: 'PAPER' }), marketExchangeOf({ venue: 'OKX_LIVE' }), marketExchangeOf(undefined)]).toEqual([undefined, undefined, undefined]);
    expect(exchangeNames(['OKX_LIVE', 'OKX_DEMO'])).toBe('OKX');
    expect(exchangeNames(['BYBIT_DEMO'])).toBe('Bybit');
    expect(exchangeNames(['BYBIT_DEMO', 'OKX_LIVE'])).toBe('OKX and Bybit');
    expect(exchangeNames(['BYBIT_DEMO'], true)).toBe('OKX and Bybit');
  });

  it('says "Close in Bybit" for an unclosable Bybit position and "Close in OKX" for OKX', () => {
    const position = (accountId: string) =>
      ({ id: 'p', accountId, symbol: 'BTCUSDT', side: 'LONG', quantity: '1', entryPrice: '1', markPrice: '1', liquidationPrice: null, margin: '1', leverage: 1, unrealizedPnl: '0', stopLoss: null, takeProfit: null, externalProtection: [], closeSupported: false }) as never;
    seed({ accounts: [account('BYBIT_DEMO'), account('OKX_DEMO', 'a2')] });
    try {
      expect(renderToStaticMarkup(<PositionsTable positions={[position('a1')]} />)).toContain('Close in Bybit');
      expect(renderToStaticMarkup(<PositionsTable positions={[position('a2')]} />)).toContain('Close in OKX');
    } finally {
      unseed();
    }
  });
});
