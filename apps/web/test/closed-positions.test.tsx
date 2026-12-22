import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import type { ExchangeClosedPosition, Position } from '@mochiprep/shared';
import { ClosedPositionsTable } from '../src/components/trading';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const okx: ExchangeClosedPosition = {
  id: 'p:1',
  accountId: 'a1',
  symbol: 'BTCUSDT',
  side: 'SHORT',
  maxQuantity: '0.02',
  entryPrice: '75000',
  exitPrice: '74900',
  realizedPnl: '2',
  feesPaid: '0.6',
  fundingPaid: '-0.1',
  netPnl: '1.25',
  status: 'CLOSED',
  closedAt: 1_000,
};
const unknown: ExchangeClosedPosition = { ...okx, side: null, maxQuantity: null, entryPrice: null, exitPrice: null, realizedPnl: null, feesPaid: null, fundingPaid: null };
const cells = (positions: (Position | ExchangeClosedPosition)[], venue: 'PAPER' | 'OKX_LIVE' | 'BYBIT_LIVE' | 'BINANCE_LIVE' = 'OKX_LIVE') => {
  const html = renderToStaticMarkup(<ClosedPositionsTable positions={positions} venue={venue} />);
  const text = (tag: string) => [...html.matchAll(new RegExp(`<${tag}[^>]*>(.*?)</${tag}>`, 'g'))].map((m) => m[1]!.replace(/<[^>]+>/g, ''));
  return { html, head: text('th'), row: text('td') };
};

describe('closed positions', () => {
  it("shows an exchange's own net result, not one worked out from the columns", () => {
    expect(cells([okx]).row.slice(1)).toEqual(['BTCUSDT', 'SHORT', '0.02', '75,000.0', '74,900.0', '+2.00', '0.60', '+0.1000', '+1.25', 'Closed']);
  });

  it('shows a dash, never a zero, for what the exchange did not report', () => {
    expect(cells([unknown]).row.slice(1)).toEqual(['BTCUSDT', '–', '–', '–', '–', '–', '–', '–', '+1.25', 'Closed']);
  });

  it('shows the full price of a pair whose tick is not known', () => {
    expect(cells([{ ...okx, symbol: 'ZZZUSDT', entryPrice: '0.00001234' }]).row[4]).toBe('0.00001234');
  });

  it('says how a position ended', () => {
    const results = (['PARTLY_CLOSED', 'LIQUIDATED', 'PARTLY_LIQUIDATED', 'AUTO_DELEVERAGED'] as const).map((status) => cells([{ ...okx, status }]).row.at(-1));
    expect(results).toEqual(['Partly closed', 'Liquidated', 'Partly liquidated', 'Auto-deleveraged']);
  });

  it("calls the size of Bybit's closing orders a size, not the position's largest", () => {
    expect(cells([okx], 'BYBIT_LIVE').head[3]).toBe('Size');
    expect(cells([okx]).head[3]).toBe('Max size');
  });

  it('says Binance has no such records instead of that nothing was closed', () => {
    const { html } = cells([], 'BINANCE_LIVE');
    expect(html).toContain('Binance does not provide closed-position records. Trades placed by MochiPrep are under Fills.');
    expect(html).not.toContain('No closed positions yet.');
    expect(cells([], 'OKX_LIVE').html).toContain('No closed positions yet.');
  });

  it('keeps working the paper net result out from the paper records', () => {
    const paper = { ...okx, netPnl: undefined, realizedPnl: '10', feesPaid: '1', fundingPaid: '2' } as unknown as Position;
    expect(cells([paper], 'PAPER').row[9]).toBe('+7.00');
  });
});
