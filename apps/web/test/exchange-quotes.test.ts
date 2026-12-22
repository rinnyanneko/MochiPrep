import { describe, expect, it, vi } from 'vitest';
import type { Quote } from '@mochiprep/shared';
import { quoteSnapshot, streamExchangeQuote, useApp } from '../src/store';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const quote = (symbol: string, last: string, source: Quote['source'] = 'REPLAY') => ({ symbol, last, source, ts: 0 }) as unknown as Quote;
const held = (source: Quote['source'], symbol: string) => useApp.getState().exchangeQuotes[source].bybit?.[symbol]?.last;

describe("another exchange's quotes", () => {
  it('keeps a quote streamed while a snapshot was on its way', () => {
    const apply = quoteSnapshot('REPLAY', 'bybit');
    // The replay moved on to the next minute before the snapshot's answer came back.
    streamExchangeQuote('bybit', quote('BTCUSDT', '75001'));
    apply([quote('BTCUSDT', '75000'), quote('ETHUSDT', '3000')]);
    expect(held('REPLAY', 'BTCUSDT')).toBe('75001');
    expect(held('REPLAY', 'ETHUSDT')).toBe('3000');
    // A snapshot asked for after it applies in full.
    quoteSnapshot('REPLAY', 'bybit')([quote('BTCUSDT', '74990')]);
    expect(held('REPLAY', 'BTCUSDT')).toBe('74990');
  });

  it('keeps a replayed price apart from the live one', () => {
    streamExchangeQuote('bybit', quote('SOLUSDT', '150', 'LIVE'));
    streamExchangeQuote('bybit', quote('SOLUSDT', '90', 'REPLAY'));
    expect(held('LIVE', 'SOLUSDT')).toBe('150');
    expect(held('REPLAY', 'SOLUSDT')).toBe('90');
  });
});
