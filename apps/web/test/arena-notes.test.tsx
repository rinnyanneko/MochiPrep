import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ArenaPage, BYBIT_OPEN_ONLY_NOTE, chartNote } from '../src/pages/Arena';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const OKX_CHART = "Each agent's own P&L since it was made, USDT. A position adds its result when it closes.";
const OKX_INTRO = "Agents trading on OKX accounts, demo or real money. P&L is the agent's own: deposits and transfers do not count, but manual trades that change its net position do. Agents sharing a pair on one account have no separate P&L.";

const page = (view: string) => {
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => (key === 'mochiprep.view.arena.view' ? JSON.stringify(view) : null),
    setItem: () => undefined,
  });
  return renderToStaticMarkup(<ArenaPage />).replaceAll('&#x27;', "'").replaceAll('&amp;', '&');
};
afterEach(() => {
  vi.unstubAllGlobals();
  vi.stubGlobal('location', { hash: '' });
});

describe('Arena notes', () => {
  it('says the Bybit view counts open positions only and is not cumulative', () => {
    expect(BYBIT_OPEN_ONLY_NOTE).toContain('Results cover open positions only: closed Bybit positions are not counted');
    expect(BYBIT_OPEN_ONLY_NOTE).toContain('not cumulative performance');
    const chart = chartNote(2, 'BYBIT');
    expect(chart).toContain(BYBIT_OPEN_ONLY_NOTE);
    expect(chart).not.toContain('since it was made');
    expect(chart).not.toContain('adds its result when it closes');
    // Even a chart of only the first agents keeps the caveat.
    expect(chartNote(9, 'BYBIT')).toContain(BYBIT_OPEN_ONLY_NOTE);
    expect(page('BYBIT')).toContain(BYBIT_OPEN_ONLY_NOTE);
  });

  it('keeps OKX\'s texts unchanged', () => {
    expect(chartNote(2, 'OKX')).toBe(OKX_CHART);
    expect(chartNote(9, 'OKX')).toBe('First 6 of 9 agents. USDT.');
    expect(chartNote(2, 'LIVE')).toBe('Paper accounts, USDT, sampled on the backend.');
    const html = page('OKX');
    expect(html).toContain(OKX_INTRO);
    expect(html).not.toContain('Bybit position');
  });
});
