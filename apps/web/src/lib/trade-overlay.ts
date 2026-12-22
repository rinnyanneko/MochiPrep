import { TIMEFRAME_MS, type DecisionRecord, type Fill, type Order, type PositionView, type SymbolId, type Timeframe } from '@mochiprep/shared';
import { actionLabel, sideLabel } from './effect';
import { qty, signedMoney } from './format';
import { t } from './i18n';
import { directionTerm } from './terms';

/** rise and fall are market direction and follow the chosen colors. danger is a status and does not. */
export type ChartTone = 'rise' | 'fall' | 'danger' | 'neutral' | 'warn' | 'info';

export interface PriceLineSpec {
  /** Stable across updates, so a moving PnL label edits the line rather than recreating it. */
  id: string;
  price: number;
  label: string;
  tone: ChartTone;
  pnl?: { text: string; tone: 'rise' | 'fall' };
}

export interface TradeMarker {
  id: string;
  /** Open time of the bar the fill belongs to. */
  barTime: number;
  /** Beside the bar, not on the fill price: text on a candle body is unreadable. */
  position: 'aboveBar' | 'belowBar';
  text: string;
  tone: ChartTone;
  shape: 'arrowUp' | 'arrowDown' | 'circle';
}

export interface TradeSummary {
  fillCount: number;
  /** Realized PnL minus fees, from fills. Funding is not included. */
  realizedNet: number;
  unrealized: number | null;
}

/** Quotes are stamped at the end of a period, so a fill at 12:15:00 belongs to the 12:00 bar. */
export const barTimeOf = (ts: number, timeframe: Timeframe) => {
  const size = TIMEFRAME_MS[timeframe];
  return Math.floor((ts - 1) / size) * size;
};

export function buildMarkers(fills: Fill[], symbol: SymbolId, timeframe: Timeframe): TradeMarker[] {
  return fills
    .filter((fill) => fill.symbol === symbol)
    .sort((a, b) => a.ts - b.ts)
    .map((fill) => {
      const pnl = Number(fill.realizedPnl);
      const label = sideLabel(fill.side, fill.effect);
      const place = { id: fill.id, barTime: barTimeOf(fill.ts, timeframe), position: fill.side === 'BUY' ? 'belowBar' : 'aboveBar' } as const;
      if (fill.liquidity === 'LIQUIDATION') {
        return { ...place, text: t('Liq {amount}', { amount: signedMoney(pnl) }), tone: 'danger', shape: 'circle' };
      }
      return {
        ...place,
        // Only a closing fill has realized PnL. An entry just says what it opened.
        text: pnl === 0 ? label : `${label} ${signedMoney(pnl)}`,
        tone: fill.side === 'BUY' ? 'rise' : 'fall',
        shape: fill.side === 'BUY' ? 'arrowUp' : 'arrowDown',
      };
    });
}

/** Fills per bar, for the hover details. */
export function fillsByBar(fills: Fill[], symbol: SymbolId, timeframe: Timeframe): Map<number, Fill[]> {
  const bars = new Map<number, Fill[]>();
  for (const fill of fills) {
    if (fill.symbol !== symbol) continue;
    const bar = barTimeOf(fill.ts, timeframe);
    bars.set(bar, [...(bars.get(bar) ?? []), fill]);
  }
  return bars;
}

export function openPnl(position: PositionView, mark: number) {
  const direction = position.side === 'LONG' ? 1 : -1;
  const pnl = (mark - Number(position.entryPrice)) * Number(position.quantity) * direction;
  const margin = Number(position.margin);
  return { pnl, roePct: margin > 0 ? (pnl / margin) * 100 : null };
}

/** Liquidation is usually too far away to keep in the chart's autoscale range. */
export function isLiquidationLine(line: PriceLineSpec) {
  return line.id.startsWith('liq:');
}

export function buildPriceLines(positions: PositionView[], orders: Order[], symbol: SymbolId, mark: number | null): PriceLineSpec[] {
  const lines: PriceLineSpec[] = [];
  for (const position of positions) {
    if (position.symbol !== symbol) continue;
    const size = `${directionTerm(position.side)} ${qty(position.quantity)}`;
    // Isolated OKX positions can share a pair, and the chart keys its lines by id.
    const id = (kind: string) => `${kind}:${position.id}`;
    if (mark === null) {
      lines.push({ id: id('entry'), price: Number(position.entryPrice), label: size, tone: position.side === 'LONG' ? 'rise' : 'fall' });
    } else {
      const { pnl, roePct } = openPnl(position, mark);
      const roe = roePct === null ? '' : ` (${roePct > 0 ? '+' : roePct < 0 ? '−' : ''}${Math.abs(roePct).toFixed(2)}%)`;
      lines.push({ id: id('entry'), price: Number(position.entryPrice), label: size, tone: position.side === 'LONG' ? 'rise' : 'fall', pnl: { text: `${signedMoney(pnl)}${roe}`, tone: pnl >= 0 ? 'rise' : 'fall' } });
    }
    if (position.takeProfit) lines.push({ id: id('tp'), price: Number(position.takeProfit), label: 'TP', tone: 'rise' });
    if (position.stopLoss) lines.push({ id: id('sl'), price: Number(position.stopLoss), label: 'SL', tone: 'fall' });
    const trail = position.trailingStop;
    // A line at 0 would flatten the candles: an exchange may send 0 until the stop is active.
    if (trail && Number(trail.triggerPrice) > 0) lines.push({ id: id('trail'), price: Number(trail.triggerPrice), label: t('Trailing SL'), tone: 'fall' });
    else if (trail && Number(trail.activationPrice) > 0) lines.push({ id: id('trail'), price: Number(trail.activationPrice), label: t('Trailing SL activates'), tone: 'info' });
    for (const s of position.trailingStages ?? []) {
      const name = { stage: s.stage, size: s.sizePct };
      if (Number(s.triggerPrice) > 0) lines.push({ id: `${id('trail')}:${s.stage}`, price: Number(s.triggerPrice), label: t('Trailing SL {stage} ({size}%)', name), tone: 'fall' });
      else if (Number(s.activationPrice) > 0) lines.push({ id: `${id('trail')}:${s.stage}`, price: Number(s.activationPrice), label: t('Trailing SL {stage} ({size}%) activates', name), tone: 'info' });
    }
    if (Number(position.liquidationPrice) > 0) lines.push({ id: id('liq'), price: Number(position.liquidationPrice), label: t('Liq'), tone: 'warn' });
  }
  for (const order of orders) {
    if (order.symbol !== symbol || order.status !== 'OPEN' || order.type !== 'LIMIT' || !order.price) continue;
    lines.push({ id: `limit:${order.id}`, price: Number(order.price), label: t('Limit {side} {quantity}', { side: sideLabel(order.side, order.effect), quantity: qty(order.quantity) }), tone: 'info' });
  }
  return lines;
}

/** Suggested entry and exits. A CLOSE has no price of its own, so it stays in the signal list. */
export function buildSignalLines(signals: DecisionRecord[], symbol: SymbolId): PriceLineSpec[] {
  return signals.flatMap((signal) => {
    const ai = signal.decision;
    const entry = signal.risk?.sized?.referencePrice;
    if (signal.symbol !== symbol || !ai || !entry) return [];
    const key = `signal:${signal.id}`;
    const lines: PriceLineSpec[] = [{ id: `${key}:entry`, price: Number(entry), label: t('Suggested {action}', { action: actionLabel(ai.action) }), tone: 'info' }];
    if (ai.takeProfit !== null) lines.push({ id: `${key}:tp`, price: ai.takeProfit, label: t('Suggested TP'), tone: 'rise' });
    // A staged entry's stop is worked out by the risk engine, not suggested by the model.
    const stop = ai.stopLoss ?? (signal.risk?.sized?.stopLoss ? Number(signal.risk.sized.stopLoss) : null);
    if (stop !== null) lines.push({ id: `${key}:sl`, price: stop, label: t('Suggested SL'), tone: 'fall' });
    return lines;
  });
}

export function summarize(fills: Fill[], positions: PositionView[], symbol: SymbolId, mark: number | null): TradeSummary {
  const mine = fills.filter((fill) => fill.symbol === symbol);
  const position = positions.find((p) => p.symbol === symbol);
  return {
    fillCount: mine.length,
    realizedNet: mine.reduce((sum, fill) => sum + Number(fill.realizedPnl) - Number(fill.fee), 0),
    unrealized: position && mark !== null ? openPnl(position, mark).pnl : null,
  };
}

