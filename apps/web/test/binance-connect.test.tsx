import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_ACCOUNT_CONFIG, DEFAULT_LIVE_LIMITS, INSTRUMENTS, type ExchangePluginList, type ExchangeStatus, type Order, type PendingInstrument } from '@mochiprep/shared';
import { ConnectForm, StatusRow, TRANSFER_WARNING, connectTargets, type ConnectTarget } from '../src/components/ExchangeCard';
import { OrdersTable, VenueBadge, WAITING_FOR_STOP, trailKindOptions } from '../src/components/trading';
import { ArenaPage, BINANCE_OPEN_ONLY_NOTE, BYBIT_OPEN_ONLY_NOTE, chartNote } from '../src/pages/Arena';
import { TradeTicket } from '../src/pages/Paper';
import { ARENA_VIEWS, arenaView, isExchangeView } from '../src/lib/arena';
import { demoLabel, exchangeIdOf, exchangeNames, isLiveVenue, stopAfterFillNote, supportsTrailingSpread, supportsTrailingStages, supportsTrailingStop, untriedStagesNote, venueSuffix } from '../src/lib/venue';
import type { AccountView } from '../src/store';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const noop = () => undefined;
const NOTE = 'Use one-way mode, Single-Asset Mode and isolated margin. Create an HMAC API key with Futures enabled and Withdrawals off. Binance cannot hold a stop on an order before it fills, so each new position is briefly unprotected until MochiPrep places its stop.';
const fields = [
  { name: 'api_key', label: 'API key', secret: true },
  { name: 'secret_key', label: 'Secret key', secret: true },
];
const binance: ConnectTarget = {
  id: 'binance',
  name: 'Binance',
  connect: { environments: ['demo', 'live'], credentialFields: fields, trailingStop: true, trailingSpread: false, attachedProtection: false },
};
const bybit: ConnectTarget = { id: 'bybit', name: 'Bybit', connect: { environments: ['demo', 'live'], credentialFields: fields, trailingStop: true } };
const okx: ConnectTarget = { id: 'okx', name: 'OKX' };
const plugins: ExchangePluginList = {
  installed: [
    { id: 'binance', name: 'Binance', version: '0.1.0', official: true, keyId: 'K', publisherKey: 'k', state: 'running', connect: binance.connect },
    { id: 'bybit', name: 'Bybit', version: '0.1.1', official: true, keyId: 'K', publisherKey: 'k', state: 'running', connect: bybit.connect },
  ],
  needed: [],
  catalog: { available: [] },
};
const status = (patch: Partial<ExchangeStatus>): ExchangeStatus => ({
  accountId: 'a1',
  name: 'Main',
  venue: 'BINANCE_DEMO',
  connected: true,
  saved: false,
  armed: true,
  healthy: true,
  lastSyncAt: null,
  error: null,
  limits: DEFAULT_LIVE_LIMITS,
  plugin: { state: 'running' },
  ...patch,
});
const form = (target: ConnectTarget) => renderToStaticMarkup(<ConnectForm target={target} preset={null} onClose={noop} />);
const row = (s: ExchangeStatus) => renderToStaticMarkup(<StatusRow status={s} onReconnect={noop} onArm={noop} />).replaceAll('&#x27;', "'");

describe('Binance connect dialog', () => {
  it('renders Binance\'s two fields from its manifest and its note', () => {
    const html = form(binance).replaceAll('&#x27;', "'");
    expect(html).toContain('API key');
    expect(html).toContain('Secret key');
    expect(html).not.toContain('Passphrase');
    expect(html).toContain(NOTE);
    expect(html).toContain('placeholder="My Binance"');
    expect(html).not.toContain('OKX');
    expect(html).not.toContain('Bybit');
  });

  it('leaves the OKX and Bybit dialogs without Binance\'s note', () => {
    for (const target of [okx, bybit]) {
      const html = form(target);
      expect(html).not.toContain('Binance');
      expect(html).not.toContain('Single-Asset Mode');
    }
    expect(form(bybit)).toContain('Use a Unified Trading Account with Isolated Margin and one-way mode.');
    expect(form(okx)).toContain('Try Demo Trading first: it needs a key created in OKX demo mode.');
  });

  it('offers Connect Binance once installed, after OKX', () => {
    expect(connectTargets(plugins).map((t) => t.id)).toEqual(['binance', 'bybit']);
  });
});

describe('Binance badges and venues', () => {
  it('badges Binance Demo and Binance, with the live one in the real-money colour', () => {
    const badge = (venue: Parameters<typeof VenueBadge>[0]['venue']) => renderToStaticMarkup(<VenueBadge venue={venue} />);
    expect(badge('BINANCE_DEMO')).toContain('>Binance Demo<');
    expect(badge('BINANCE_LIVE')).toContain('>Binance<');
    expect(badge('BINANCE_LIVE')).toBe(badge('BYBIT_LIVE').replace('Bybit', 'Binance'));
  });

  it('treats BINANCE_LIVE as real money and names Binance', () => {
    expect(isLiveVenue('BINANCE_LIVE')).toBe(true);
    expect(isLiveVenue('BINANCE_DEMO')).toBe(false);
    expect(exchangeIdOf('BINANCE_DEMO')).toBe('binance');
    expect(demoLabel('BINANCE_DEMO')).toBe('Binance Demo');
    expect(venueSuffix('BINANCE_LIVE')).toBe(' (REAL MONEY)');
    expect(venueSuffix('BINANCE_DEMO')).toBe(' (Binance Demo)');
    expect(exchangeNames(['BINANCE_DEMO', 'BYBIT_LIVE', 'OKX_DEMO'])).toBe('OKX, Binance and Bybit');
  });
});

describe('Trailing stages', () => {
  it('are offered on paper and on an exchange whose manifest declares them, real money included', () => {
    const connect = (target: ConnectTarget, trailingStages?: boolean) => ({ ...target, connect: { environments: ['demo', 'live'], credentialFields: fields, trailingStop: true, trailingStages } });
    const list = (...targets: unknown[]) => ({ ...plugins, installed: targets }) as ExchangePluginList;
    const declared = list(connect(okx, true), connect(bybit));
    expect(supportsTrailingStages('PAPER', null)).toBe(true);
    expect(supportsTrailingStages('OKX_DEMO', declared)).toBe(true);
    expect(supportsTrailingStages('OKX_LIVE', declared)).toBe(true);
    expect(supportsTrailingStages('BYBIT_DEMO', declared)).toBe(false);
    // An OKX plugin from before stages.
    expect(supportsTrailingStages('OKX_DEMO', list(connect(okx)))).toBe(false);
    expect(supportsTrailingStages('OKX_LIVE', list(connect(okx)))).toBe(false);
  });

  it('are known for OKX before the plugin list loads, so an open form keeps the setting', () => {
    expect(supportsTrailingStages('OKX_DEMO', null)).toBe(true);
    expect(supportsTrailingStages('OKX_LIVE', null)).toBe(true);
    expect(supportsTrailingStages('BINANCE_DEMO', null)).toBe(false);
  });

  it('say on real money alone that they never ran on the exchange itself', () => {
    expect(untriedStagesNote('OKX_LIVE')).toContain('never on OKX itself');
    expect(untriedStagesNote('OKX_DEMO')).toBeNull();
    expect(untriedStagesNote('PAPER')).toBeNull();
  });
});

describe('Trailing on Binance', () => {
  it('offers the ratio only where the manifest says the exchange cannot trail by a spread', () => {
    expect(supportsTrailingStop('BINANCE_LIVE', plugins)).toBe(true);
    expect(supportsTrailingSpread('BINANCE_LIVE', plugins)).toBe(false);
    expect(supportsTrailingSpread('BINANCE_DEMO', plugins)).toBe(false);
    // Bybit, OKX and paper keep the price option, as before.
    expect(supportsTrailingSpread('BYBIT_LIVE', plugins)).toBe(true);
    expect(supportsTrailingSpread('OKX_LIVE', plugins)).toBe(true);
    expect(supportsTrailingSpread('OKX_LIVE', null)).toBe(true);
    expect(supportsTrailingSpread('PAPER', plugins)).toBe(true);
    expect(trailKindOptions(false).map((o) => o.value)).toEqual(['NONE', 'RATIO']);
    expect(trailKindOptions(true).map((o) => o.value)).toEqual(['NONE', 'RATIO', 'SPREAD']);
  });

  it('tells an agent on Binance that a new position is briefly unprotected, and no one else', () => {
    expect(stopAfterFillNote('BINANCE_DEMO', plugins)).toBe(
      'Binance cannot hold a stop on an order before it fills, so each position this agent opens is briefly unprotected until MochiPrep places its stop.',
    );
    expect(stopAfterFillNote('BYBIT_LIVE', plugins)).toBeNull();
    expect(stopAfterFillNote('OKX_LIVE', plugins)).toBeNull();
    expect(stopAfterFillNote('PAPER', plugins)).toBeNull();
    expect(stopAfterFillNote('BINANCE_DEMO', null)).toBeNull();
  });
});

describe('Binance account row', () => {
  const fill = { symbol: 'BTCUSDT', side: 'LONG' as const, reason: 'Binance refused the stop loss for a fill: Binance -1111: injected', since: 1 };

  it('warns for each fill without its stop: the pair, the side and why', () => {
    const html = row(status({ unprotectedFills: [fill, { ...fill, symbol: 'ETHUSDT', side: 'SHORT' }] }));
    expect(html).toContain('BTCUSDT LONG has no working stop on the exchange yet. Close it or set a stop. Binance refused the stop loss for a fill: Binance -1111: injected');
    expect(html).toContain('ETHUSDT SHORT has no working stop on the exchange yet.');
    expect(html.match(/data-testid="unprotected-fill"/g)).toHaveLength(2);
  });

  it('shows the Demo permissions warning the server gives', () => {
    const html = row(status({ permissionsUnverified: true }));
    // The same literal Rust's `web_copied_texts_are_pinned` holds the server to.
    expect(html).toContain('Binance Demo cannot report this key\'s permissions. Demo funds are not real.');
    expect(TRANSFER_WARNING).toBe('This key can transfer funds out of this account. MochiPrep never transfers, but anyone holding the key could.');
    expect(row(status({ permissionsUnverified: true, connected: false }))).not.toContain('cannot report');
  });

  it('adds nothing to a row without them, so OKX and Bybit rows are unchanged', () => {
    for (const venue of ['OKX_LIVE', 'BYBIT_DEMO', 'BINANCE_DEMO'] as const) {
      const html = row(status({ venue }));
      expect(html).not.toContain('no working stop');
      expect(html).not.toContain('cannot report');
    }
    expect(row(status({ venue: 'BYBIT_LIVE', canTransfer: true }))).toContain(TRANSFER_WARNING);
  });
});

describe('Held take profit on Binance', () => {
  const order = (patch: Partial<Order>): Order =>
    ({ id: 'o1', accountId: 'a1', symbol: 'BTCUSDT', side: 'SELL', type: 'TAKE_PROFIT_MARKET', status: 'OPEN', quantity: '0.001', price: null, triggerPrice: '80000', avgFillPrice: null, reduceOnly: true, createdAt: 0, rejectReason: null, exchangeOrderId: null, ...patch }) as Order;
  const table = (orders: Order[]) => renderToStaticMarkup(<OrdersTable orders={orders} exchange emptyText="none" />);

  it('labels a take profit or trailing row the server marks held while its entry is still filling', () => {
    expect(table([order({ waitsForStop: true })])).toContain(WAITING_FOR_STOP);
    expect(table([order({ type: 'TRAILING_STOP_MARKET', waitsForStop: true })])).toContain(WAITING_FOR_STOP);
  });

  it('leaves a live take profit unlabelled, even beside an unprotected fill of its pair', () => {
    // The fill's stop failed, so the account row warns; the take profit itself is on Binance.
    const live = order({ exchangeOrderId: '1000123' });
    expect(table([live])).not.toContain(WAITING_FOR_STOP);
    expect(table([order({ id: 'o2', type: 'STOP_MARKET', status: 'REJECTED', rejectReason: 'Binance -1111: injected' }), live])).not.toContain(WAITING_FOR_STOP);
  });

  it('leaves stops, closed rows and unmarked rows unlabelled', () => {
    expect(table([order({ type: 'STOP_MARKET', waitsForStop: true })])).not.toContain(WAITING_FOR_STOP);
    expect(table([order({ status: 'FILLED', waitsForStop: true })])).not.toContain(WAITING_FOR_STOP);
    expect(table([order({ status: 'CANCELED', waitsForStop: true })])).not.toContain(WAITING_FOR_STOP);
    expect(table([order({})])).not.toContain(WAITING_FOR_STOP);
  });
});

describe('Pending Binance pair in the order ticket', () => {
  const SOL = "Binance has not reported SOLUSDT's leverage brackets yet. Reconnect a Binance account to read them.";
  const pending: Record<string, PendingInstrument> = { SOLUSDT: { ...INSTRUMENTS.BTCUSDT!, symbol: 'SOLUSDT', baseCurrency: 'SOL', notTradable: SOL } };
  const account = { id: 'a1', name: 'Main', source: 'LIVE', venue: 'BINANCE_DEMO', isDemo: true, config: DEFAULT_ACCOUNT_CONFIG, balance: { availableBalance: '0' } } as unknown as AccountView;
  beforeEach(() => {
    vi.stubGlobal('localStorage', { getItem: () => null, setItem: noop, removeItem: noop });
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.stubGlobal('location', { hash: '' });
  });
  const ticket = (symbol: string) =>
    renderToStaticMarkup(<TradeTicket account={account} symbol={symbol} positions={[]} specs={{ BTCUSDT: INSTRUMENTS.BTCUSDT! }} pending={pending} />).replaceAll('&#x27;', "'");

  it('shows the server\'s text and offers only a reduce-only exit', () => {
    const html = ticket('SOLUSDT');
    expect(html).toContain(SOL);
    expect(html).toContain('data-testid="ticket-not-tradable"');
    // The server sends no quote or candles for it, so the empty price is explained.
    expect(html).toContain('No price data until Binance reports the leverage brackets.');
    // Reduce only is on and locked, so no LONG or SHORT entry is offered.
    expect(html).toMatch(/<input type="checkbox" disabled=""[^>]*checked=""\/> Reduce only/);
    expect(html).not.toContain('>LONG<');
    expect(html).toContain('Position to reduce');
  });

  it('leaves a tradable pair\'s ticket as it was', () => {
    const html = ticket('BTCUSDT');
    expect(html).not.toContain('ticket-not-tradable');
    expect(html).toContain('>LONG<');
  });
});

describe('Binance Arena view', () => {
  const page = (view: string) => {
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => (key === 'mochiprep.view.arena.view' ? JSON.stringify(view) : null),
      setItem: () => undefined,
    });
    const html = renderToStaticMarkup(<ArenaPage />).replaceAll('&#x27;', "'").replaceAll('&amp;', '&');
    vi.unstubAllGlobals();
    vi.stubGlobal('location', { hash: '' });
    return html;
  };

  it('puts Binance rows in their own view, which counts open positions only', () => {
    expect(ARENA_VIEWS).toContain('BINANCE');
    expect(arenaView({ source: 'LIVE', venue: 'BINANCE_LIVE' })).toBe('BINANCE');
    expect(arenaView({ source: 'LIVE', venue: 'BINANCE_DEMO' })).toBe('BINANCE');
    expect(isExchangeView('BINANCE')).toBe(true);
    expect(BINANCE_OPEN_ONLY_NOTE).toContain('Results cover open positions only: closed Binance positions are not counted');
    expect(BINANCE_OPEN_ONLY_NOTE).toContain('not cumulative performance');
    expect(chartNote(2, 'BINANCE')).toContain(BINANCE_OPEN_ONLY_NOTE);
    expect(chartNote(9, 'BINANCE')).toContain(BINANCE_OPEN_ONLY_NOTE);
    expect(chartNote(2, 'BYBIT')).not.toContain('Binance');
    const html = page('BINANCE');
    expect(html).toContain(BINANCE_OPEN_ONLY_NOTE);
    expect(html).toContain('No agents on Binance accounts yet');
    expect(page('BYBIT')).toContain(BYBIT_OPEN_ONLY_NOTE);
  });
});
