import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_ACCOUNT_CONFIG, INSTRUMENTS, type InstrumentSpecification } from '@mochiprep/shared';
import { TradeTicket, roundDownToStep } from '../src/pages/Paper';
import { UNKNOWN_TICK, price } from '../src/lib/format';
import { accountPriceTick, type AccountView } from '../src/store';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const spec = (symbol: string, base: string, quantityStep: string, priceTick: string): InstrumentSpecification => ({
  ...INSTRUMENTS.BTCUSDT!,
  symbol,
  baseCurrency: base,
  quantityStep,
  minQuantity: quantityStep,
  priceTick,
});
// Bybit's steps differ from OKX's, and it lists pairs the shared (OKX) registry does not.
const bybitSpecs = {
  BTCUSDT: spec('BTCUSDT', 'BTC', '0.001', '0.10'),
  ONLYBYBITUSDT: spec('ONLYBYBITUSDT', 'ONLYB', '5', '0.0001'),
};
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

beforeEach(() => {
  // The ticket is in quantity mode, so its size field names the instrument's base currency.
  const store = new Map<string, string>([['mochiprep.view.ticket.a1.mode', '"QTY"']]);
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => void store.set(key, value),
    removeItem: (key: string) => void store.delete(key),
  });
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.stubGlobal('location', { hash: '' });
});

const render = (venue: AccountView['venue'], symbol: string, specs: Record<string, InstrumentSpecification> | null) =>
  renderToStaticMarkup(<TradeTicket account={account(venue)} symbol={symbol} positions={[]} specs={specs} />);

describe('Order ticket specifications', () => {
  it('sizes a Bybit-only pair with Bybit\'s specification instead of crashing', () => {
    expect(INSTRUMENTS.ONLYBYBITUSDT).toBeUndefined();
    const html = render('BYBIT_DEMO', 'ONLYBYBITUSDT', bybitSpecs);
    expect(html).toContain('data-testid="order-ticket"');
    expect(html).toContain('Quantity (ONLYB)');
  });

  it('shows a clear state for a pair the account\'s exchange does not list', () => {
    const html = render('BYBIT_LIVE', 'ETHUSDT', bybitSpecs);
    expect(html).not.toContain('data-testid="order-ticket"');
    expect(html).toContain('ETHUSDT is not listed on Bybit. Pick another pair to trade.');
  });

  it('offers no ticket while the exchange\'s specifications load', () => {
    const html = render('BYBIT_DEMO', 'BTCUSDT', null);
    expect(html).not.toContain('data-testid="order-ticket"');
    expect(html).toContain('Bybit&#x27;s contract specifications are not known yet');
  });

  it('does not say a pair is not listed while the exchange registry is empty', () => {
    const html = render('BYBIT_DEMO', 'BTCUSDT', {});
    expect(html).not.toContain('not listed');
    expect(html).toContain('not known yet');
  });

  it('says why the exchange specifications failed to load, and offers a retry', () => {
    const html = renderToStaticMarkup(
      <TradeTicket account={account('BYBIT_DEMO')} symbol="BTCUSDT" positions={[]} specs={null} specsError="Network error" onRetrySpecs={() => undefined} />,
    );
    expect(html).not.toContain('data-testid="order-ticket"');
    expect(html).not.toContain('Loading');
    expect(html).toContain('Bybit&#x27;s contract specifications could not be loaded: Network error');
    expect(html).toContain('role="alert"');
    expect(html).toContain('Retry');
  });

  it('keeps OKX\'s ticket on the shared registry, which Bybit\'s specifications leave untouched', () => {
    const okxStep = INSTRUMENTS.BTCUSDT!.quantityStep;
    render('BYBIT_DEMO', 'BTCUSDT', bybitSpecs);
    expect(INSTRUMENTS.BTCUSDT!.quantityStep).toBe(okxStep);
    const html = render('OKX_DEMO', 'BTCUSDT', INSTRUMENTS);
    expect(html).toContain('data-testid="order-ticket"');
    expect(html).toContain('Quantity (BTC)');
  });

  it('rounds a size down to the account\'s own exchange step', () => {
    expect(roundDownToStep(0.12345, bybitSpecs.BTCUSDT.quantityStep)).toBe(0.123);
    expect(roundDownToStep(0.12345, INSTRUMENTS.BTCUSDT!.quantityStep)).toBe(0.1234);
    expect(roundDownToStep(14, bybitSpecs.ONLYBYBITUSDT.quantityStep)).toBe(10);
  });

  it('formats prices with the given exchange tick, and OKX\'s registry tick without one', () => {
    expect(price(1.234567, 'ONLYBYBITUSDT', bybitSpecs.ONLYBYBITUSDT.priceTick)).toBe('1.2346');
    expect(price(100, 'BTCUSDT')).toBe('100.0');
  });
});

describe('Order ticket stop loss', () => {
  const stopField = (html: string) => /Stop loss<\/span>(<input[^>]*>)/.exec(html)?.[1];

  it('says a stop is required on an exchange account, demo or real, which refuses an entry without one', () => {
    for (const venue of ['OKX_LIVE', 'OKX_DEMO', 'BYBIT_LIVE', 'BINANCE_DEMO'] as const) {
      expect(stopField(render(venue, 'BTCUSDT', bybitSpecs)), venue).toContain('placeholder="Required"');
    }
  });

  it('says a stop is optional on a paper account', () => {
    expect(stopField(render('PAPER', 'BTCUSDT', INSTRUMENTS))).toContain('placeholder="Optional"');
  });
});

describe('Price ticks by account', () => {
  const accounts = [account('BYBIT_DEMO', 'bybit'), account('OKX_LIVE', 'okx'), account('PAPER', 'paper')];
  const ticks = { bybit: { BTCUSDT: '0.10', ONLYBYBITUSDT: '0.0001' } };

  it('shows a Bybit account at the Bybit tick, so a sub-cent pair does not read 0.00', () => {
    const tick = accountPriceTick(accounts, ticks, 'bybit', 'ONLYBYBITUSDT');
    expect(tick).toBe('0.0001');
    expect(price('0.00123', 'ONLYBYBITUSDT', tick)).toBe('0.0012');
    expect(price('0.00123', 'ONLYBYBITUSDT')).toBe('0.00');
  });

  it('leaves OKX and paper accounts on the shared registry tick, as before', () => {
    expect(accountPriceTick(accounts, ticks, 'okx', 'BTCUSDT')).toBeUndefined();
    expect(accountPriceTick(accounts, ticks, 'paper', 'BTCUSDT')).toBeUndefined();
  });

  it('never uses the OKX tick for a Bybit account whose tick is unknown: the price shows a dash', () => {
    for (const unknown of [accountPriceTick(accounts, null, 'bybit', 'BTCUSDT'), accountPriceTick(accounts, { bybit: {} }, 'bybit', 'BTCUSDT')]) {
      expect(unknown).toBe(UNKNOWN_TICK);
      expect(price('65000.5', 'BTCUSDT', unknown)).toBe('–');
    }
    // An account that is not listed at all is paper-like: the shared registry.
    expect(accountPriceTick(accounts, ticks, 'unknown', 'BTCUSDT')).toBeUndefined();
  });
});
