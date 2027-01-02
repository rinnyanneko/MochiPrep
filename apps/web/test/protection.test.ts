import { describe, expect, it } from 'vitest';
import type { ExternalProtection, TrailingStageView } from '@mochiprep/shared';
import { aiStagesText, externalBadgeLabel, lacksStop, rowProblem, rowsOf, stagesText, trailingChange, trailingText, type StageRow } from '../src/lib/protection';

const order = (kind: ExternalProtection['kind'], detail: string): ExternalProtection => ({ kind, triggerPrice: '74000', detail });

describe('externalBadgeLabel', () => {
  it('calls the owner\'s own OKX orders External', () => {
    expect(externalBadgeLabel(order('STOP_LOSS', 'SL trigger 74000'), '74,000')).toBe('External SL 74,000');
    expect(externalBadgeLabel(order('TRAILING', 'trail'), null)).toBe('External trail');
  });

  it('does not call our own algo with a pending cancel External', () => {
    expect(externalBadgeLabel(order('TAKE_PROFIT', 'ours, cancel pending: TP trigger 74000'), '74,000')).toBe('Cancel pending TP 74,000');
    expect(externalBadgeLabel(order('TRAILING', 'ours, cancel pending: trail'), null)).toBe('Cancel pending trail');
  });
});

describe('trailingText', () => {
  it('describes a suggested or stored trailing stop', () => {
    expect(trailingText({ kind: 'RATIO', callback: 0.015, activationPrice: null })).toBe('1.5% callback');
    expect(trailingText({ kind: 'SPREAD', callback: '150.5', activationPrice: '68000' })).toBe('150.5 USDT callback, from 68000');
    expect(trailingText(null)).toBe('none');
  });
});

describe('trailing stop rows', () => {
  const stage = (stage: number, sizePct: number, activationPrice: string | null, extreme: string | null = null): TrailingStageView => ({ stage, kind: 'RATIO', callback: '0.012', activationPrice, extreme, triggerPrice: null, sizePct, quantity: '1' });
  const row = (patch: Partial<StageRow> = {}): StageRow => ({ kind: 'RATIO', callback: '2', sizePct: '100', start: 'NOW', price: '', ...patch });

  it('reads a single trailing stop and stages as rows, a ratio as a percent', () => {
    const single = { kind: 'RATIO', callback: '0.02', activationPrice: null, extreme: '104', triggerPrice: '101' } as const;
    expect(rowsOf({ trailingStop: single })).toEqual([{ stage: 1, active: true, kind: 'RATIO', callback: '2', sizePct: '100', start: 'NOW', price: '' }]);
    expect(rowsOf({ trailingStop: null, trailingStages: [stage(1, 100, null), stage(3, 50, '105')] })).toEqual([
      { stage: 1, active: false, kind: 'RATIO', callback: '1.2', sizePct: '100', start: 'NOW', price: '' },
      { stage: 3, active: false, kind: 'RATIO', callback: '1.2', sizePct: '50', start: 'PRICE', price: '105' },
    ]);
    expect(rowsOf({ trailingStop: null })).toEqual([]);
  });

  it('sends only what changed', () => {
    const before = rowsOf({ trailingStop: null, trailingStages: [stage(1, 100, null), stage(2, 50, '105')] });
    expect(trailingChange(before, before, true)).toEqual({});
    expect(trailingChange([], [], true)).toEqual({});
    expect(trailingChange([], before, true)).toEqual({ trailingStop: null, trailingStages: null });
    // Two rows are stages; one that closes everything is the ordinary trailing stop.
    expect(trailingChange([row(), row({ callback: '1.2', sizePct: '50', start: 'BREAKEVEN' })], [], true)).toEqual({
      trailingStages: [
        { kind: 'RATIO', callback: '0.02', sizePct: 100, start: null },
        { kind: 'RATIO', callback: '0.012', sizePct: 50, start: 'BREAKEVEN' },
      ],
    });
    expect(trailingChange([row({ start: 'PRICE', price: '105' })], before, true)).toEqual({
      trailingStop: { kind: 'RATIO', callback: '0.02', activationPrice: '105' },
      trailingStages: null,
    });
    // Neither a part nor a break-even start can be said with the ordinary one.
    expect(trailingChange([row({ sizePct: '50' })], [], true)).toEqual({ trailingStages: [{ kind: 'RATIO', callback: '0.02', sizePct: 50, start: null }] });
    expect(trailingChange([row({ start: 'BREAKEVEN' })], [], true)).toEqual({ trailingStages: [{ kind: 'RATIO', callback: '0.02', sizePct: 100, start: 'BREAKEVEN' }] });
  });

  it('starts a changed row at once when it was already tracking from its price', () => {
    const before = rowsOf({ trailingStop: null, trailingStages: [stage(1, 100, null, '108'), stage(2, 50, '105', '108'), stage(3, 100, '110')] });
    const edited = (index: number, patch: Partial<StageRow>) => trailingChange(before.map((r, i) => (i === index ? { ...r, ...patch } : r)), before, true).trailingStages!.map((s) => s.start);
    // The price passed 105 long ago, so asking for it again would be refused. The rest stay as they are.
    expect(edited(1, { callback: '1' })).toEqual([null, null, '110']);
    expect(edited(1, { price: '107' })).toEqual([null, '107', '110']);
    expect(edited(2, { callback: '0.5' })).toEqual([null, '105', '110']);
    // An exchange reports where it would close now, never the best price it follows.
    const onExchange = rowsOf({ trailingStop: { kind: 'RATIO', callback: '0.02', activationPrice: '105', extreme: null, triggerPrice: '106' } });
    expect(trailingChange([{ ...onExchange[0]!, callback: '1' }], onExchange, true)).toMatchObject({ trailingStop: { callback: '0.01', activationPrice: null } });
    const single = rowsOf({ trailingStop: { kind: 'RATIO', callback: '0.02', activationPrice: '105', extreme: '108', triggerPrice: '106' } });
    expect(trailingChange([{ ...single[0]!, callback: '1' }], single, true).trailingStop).toEqual({ kind: 'RATIO', callback: '0.01', activationPrice: null });
  });

  it('never mentions stages where the exchange has none', () => {
    expect(trailingChange([row()], [], false)).toEqual({ trailingStop: { kind: 'RATIO', callback: '0.02', activationPrice: null } });
    expect(trailingChange([], [row()], false)).toEqual({ trailingStop: null });
  });

  it('says what a row is missing', () => {
    expect(rowProblem(row())).toBeNull();
    expect(rowProblem(row({ callback: '' }))).toMatch(/callback/);
    expect(rowProblem(row({ sizePct: '5' }))).toMatch(/10 to 100/);
    expect(rowProblem(row({ sizePct: '33.3' }))).toMatch(/10 to 100/);
    expect(rowProblem(row({ start: 'PRICE' }))).toMatch(/price/);
  });

  it('tells when nothing stops the position from the start', () => {
    expect(lacksStop('', [])).toBe(true);
    expect(lacksStop('', [row({ sizePct: '50' })])).toBe(true);
    expect(lacksStop(' ', [row({ start: 'BREAKEVEN' })])).toBe(true);
    expect(lacksStop('98', [])).toBe(false);
    expect(lacksStop('', [row({ sizePct: '50' }), row()])).toBe(false);
  });

  it('describes stages in force and suggested ones', () => {
    expect(stagesText([stage(1, 100, null), stage(3, 50, '105')])).toBe('1: 100%, 1.2% callback; 3: 50%, 1.2% callback, from 105');
    expect(aiStagesText({ kind: 'SPREAD', stages: [{ callback: 2, sizePct: 100, start: null }, { callback: 1.5, sizePct: 50, start: 'BREAKEVEN' }] })).toBe('1: 100%, 2 USDT callback; 2: 50%, 1.5 USDT callback, from break-even');
  });
});
