import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import type { DecisionRecord, PositionView, TrailingStageView } from '@mochiprep/shared';
import { DecisionDetail, PositionsTable, TrailingRows } from '../src/components/trading';
import type { StageRow } from '../src/lib/protection';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const row = (patch: Partial<StageRow> = {}): StageRow => ({ stage: 1, active: true, kind: 'RATIO', callback: '2', sizePct: '100', start: 'NOW', price: '', ...patch });
const render = (rows: StageRow[], before: StageRow[] = rows, stopLoss = '90') => renderToStaticMarkup(<TrailingRows rows={rows} before={before} stopLoss={stopLoss} canSpread onChange={() => {}} />);
const count = (html: string, text: string) => html.split(text).length - 1;

describe('TrailingRows', () => {
  it('offers another row up to five', () => {
    expect(render([])).toContain('Add trailing stop');
    const four = render([1, 2, 3, 4].map((stage) => row({ stage })));
    expect(count(four, 'data-testid="trailing-row"')).toBe(4);
    expect(four).toContain('Add trailing stop');
    expect(render([1, 2, 3, 4, 5].map((stage) => row({ stage })))).not.toContain('Add trailing stop');
  });

  it('asks for a price only when the row starts at one', () => {
    expect(render([row()])).not.toContain('Start price');
    expect(render([row({ start: 'BREAKEVEN' })])).not.toContain('Start price');
    expect(render([row({ start: 'PRICE', price: '105' })])).toContain('value="105"');
  });

  it('says that a changed row loses its best price, and only that row', () => {
    const before = [row(), row({ stage: 2, sizePct: '50' })];
    const note = 'starts over';
    expect(render(before)).not.toContain(note);
    expect(count(render([before[0]!, { ...before[1]!, callback: '1' }], before), note)).toBe(1);
    // A row still waiting for its price, or a new one, has nothing to lose.
    const waiting = row({ stage: 3, active: false, start: 'PRICE', price: '105' });
    expect(render([{ ...waiting, callback: '1' }], [waiting])).not.toContain(note);
    expect(render([...before, row({ stage: undefined })], before)).not.toContain(note);
  });

  it('warns when nothing stops the position from the start', () => {
    const warning = 'data-testid="no-stop"';
    expect(render([row({ sizePct: '50' })], [], '')).toContain(warning);
    expect(render([row()], [], '')).not.toContain(warning);
    expect(render([], [], '95')).not.toContain(warning);
  });

  it('shows the account\'s note once the rows are more than one ordinary trailing stop', () => {
    const noted = (rows: StageRow[], note: string | null = 'Never on OKX itself') => renderToStaticMarkup(<TrailingRows rows={rows} before={[]} stopLoss="90" canSpread note={note} onChange={() => {}} />);
    const shown = 'data-testid="untried-stages"';
    expect(noted([row(), row({ stage: 2, sizePct: '50' })])).toContain('Never on OKX itself');
    expect(noted([row({ sizePct: '50' })])).toContain(shown);
    expect(noted([row({ start: 'BREAKEVEN' })])).toContain(shown);
    // One trailing stop on the whole position is what an account always could have.
    expect(noted([row()])).not.toContain(shown);
    expect(noted([])).not.toContain(shown);
    // While the callback is still being typed.
    for (const callback of ['', '-', '1.', 'x']) expect(noted([row({ callback }), row({ stage: 2, callback })])).toContain(shown);
    expect(noted([row(), row({ stage: 2 })], null)).not.toContain(shown);
  });
});

describe('PositionsTable', () => {
  it('shows one badge for each stage', () => {
    const stage = (n: number, sizePct: number, triggerPrice: string | null): TrailingStageView => ({ stage: n, sizePct, kind: 'SPREAD', callback: '2', activationPrice: triggerPrice ? null : '105', extreme: null, triggerPrice, quantity: '1' });
    const position = {
      id: 'p1', accountId: 'a1', symbol: 'BTCUSDT', side: 'LONG', quantity: '1', entryPrice: '100', leverage: 3, margin: '33', liquidationPrice: '70', status: 'OPEN', markPrice: '100', unrealizedPnl: '0',
      stopLoss: '97.8', takeProfit: null, trailingStop: null, externalProtection: [], trailingStages: [stage(1, 100, '98'), stage(3, 50, null)],
    } as unknown as PositionView;
    const html = renderToStaticMarkup(<PositionsTable positions={[position]} />);
    expect(count(html, 'data-testid="trailing-stage"')).toBe(2);
    expect(html).toContain('100%');
    expect(html).toContain('from 105');
  });
});

describe('DecisionDetail', () => {
  it('lists the stages the agent asked for and the stop worked out for them', () => {
    const decision = {
      id: 'd', agentName: 'Kinako', accountId: 'a1', symbol: 'BTCUSDT', createdAt: 0, outcome: 'EXECUTED', outcomeDetail: null, isMock: false,
      decision: {
        symbol: 'BTCUSDT', action: 'LONG', orderType: 'MARKET', entryPrice: null, stopLoss: null, takeProfit: null, leverage: 3, confidence: 0.6, reason: 'r', expiresAt: null,
        trailingStages: { kind: 'RATIO', stages: [{ callback: 0.02, sizePct: 100, start: null }, { callback: 0.012, sizePct: 50, start: 'BREAKEVEN' }] },
      },
      risk: { approved: true, checks: [], rejectionReasons: [], sized: { quantity: '1', leverage: 3, notional: '100', margin: '33', riskAmount: '2.2', referencePrice: '100', estimatedLiquidationPrice: '70', stopLoss: '97.8' } },
      news: null, newsError: null, venue: 'PAPER', source: 'LIVE', ts: 0, trigger: 'MANUAL', orderId: null, fillIds: [], latencyMs: null, estimatedCost: null,  protectionBefore: null, protectionAfter: { stopLoss: '97.8', takeProfit: null, trailingStop: null, trailingStages: [{ stage: 2, sizePct: 50, kind: 'RATIO', callback: '0.012', activationPrice: '101' }] },
    } as unknown as DecisionRecord;
    const html = renderToStaticMarkup(<DecisionDetail decision={decision} />);
    expect(html).toContain('1: 100%, 2% callback; 2: 50%, 1.2% callback, from break-even');
    expect(html).toContain('97.8');
    expect(html).toContain('2: 50%, 1.2% callback, from 101');
  });
});
