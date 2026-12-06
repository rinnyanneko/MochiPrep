import { INSTRUMENTS, type SymbolId } from '@mochiprep/shared';

type Num = string | number | null | undefined;

const toNumber = (v: Num) => (v === null || v === undefined || v === '' ? Number.NaN : Number(v));

export function money(v: Num, digits = 2): string {
  const n = toNumber(v);
  if (Number.isNaN(n)) return '–';
  return n.toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits });
}

export function signedMoney(v: Num, digits = 2): string {
  const n = toNumber(v);
  if (Number.isNaN(n)) return '–';
  return `${n > 0 ? '+' : n < 0 ? '−' : ''}${money(Math.abs(n), digits)}`;
}

export function pct(v: Num, digits = 2): string {
  const n = toNumber(v);
  if (Number.isNaN(n)) return '–';
  return `${n > 0 ? '+' : n < 0 ? '−' : ''}${Math.abs(n).toFixed(digits)}%`;
}

/**
 * The tick of a pair on a non-OKX exchange that is not known (its specifications are loading or
 * could not be loaded). A price at the shared registry's (OKX's) tick would be wrong there, so
 * `price` shows a dash instead.
 */
export const UNKNOWN_TICK = '';

/** `tick` is the account's own exchange's tick; without it, the shared registry's (OKX's). */
export function priceDigits(symbol: SymbolId, tick?: string): number {
  return (tick ?? INSTRUMENTS[symbol]?.priceTick)?.split('.')[1]?.length ?? 2;
}

export function price(v: Num, symbol: SymbolId, tick?: string): string {
  return tick === UNKNOWN_TICK ? '–' : money(v, priceDigits(symbol, tick));
}

export function qty(v: Num): string {
  const n = toNumber(v);
  if (Number.isNaN(n)) return '–';
  return n.toLocaleString('en-US', { maximumFractionDigits: 6 });
}

export const shortId = (id: string | null | undefined) => (id ? id.replace(/^[a-z]+_/, '').slice(0, 8) : '–');

export const pnlClass = (v: Num) => {
  const n = toNumber(v);
  return n > 0 ? 'text-rise' : n < 0 ? 'text-fall' : 'text-ink-2';
};
