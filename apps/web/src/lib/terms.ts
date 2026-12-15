import type { PositionSide } from '@mochiprep/shared';
import type { Locale } from './i18n';

/**
 * The user's own words for long, short and profit. Display only: the API, the store and the AI
 * prompts keep BUY/SELL and LONG/SHORT.
 */
export type DirectionPreset = 'long-short' | 'buy-sell' | 'han';
export type ProfitPreset = 'PnL' | 'P&L' | 'local';
export type DirectionTerms = { preset: DirectionPreset } | { preset: 'custom'; long: string; short: string };
export type ProfitTerms = { preset: ProfitPreset } | { preset: 'custom'; text: string };
export interface Terms {
  direction: DirectionTerms;
  profit: ProfitTerms;
}

export const DIRECTION_PRESETS: Record<DirectionPreset, Record<PositionSide, string>> = {
  'long-short': { LONG: 'LONG', SHORT: 'SHORT' },
  'buy-sell': { LONG: 'BUY', SHORT: 'SELL' },
  han: { LONG: '多', SHORT: '空' },
};
export const PROFIT_PRESETS: readonly ProfitPreset[] = ['PnL', 'P&L', 'local'];
export const DEFAULT_TERMS: Terms = { direction: { preset: 'long-short' }, profit: { preset: 'PnL' } };

/** Long enough for a word in any of the languages, short enough for a table cell. */
export const TERM_MAX = 12;

/** A custom term as kept, or null when it is empty or too long. Counted in characters, not UTF-16 units. */
export function cleanTerm(value: unknown): string | null {
  if (typeof value !== 'string') return null;
  const text = value.trim();
  return text !== '' && Array.from(text).length <= TERM_MAX ? text : null;
}

/** Custom direction terms, or null when either is unusable or both are the same word. */
export function customDirection(long: unknown, short: unknown): DirectionTerms | null {
  const [l, s] = [cleanTerm(long), cleanTerm(short)];
  return l && s && l.toLowerCase() !== s.toLowerCase() ? { preset: 'custom', long: l, short: s } : null;
}

const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === 'object' && value !== null;

function parseDirection(value: unknown): DirectionTerms | null {
  if (!isRecord(value)) return null;
  if (value.preset === 'custom') return customDirection(value.long, value.short);
  return typeof value.preset === 'string' && Object.hasOwn(DIRECTION_PRESETS, value.preset) ? { preset: value.preset as DirectionPreset } : null;
}

function parseProfit(value: unknown): ProfitTerms | null {
  if (!isRecord(value)) return null;
  if (value.preset === 'custom') {
    const text = cleanTerm(value.text);
    return text ? { preset: 'custom', text } : null;
  }
  return PROFIT_PRESETS.includes(value.preset as ProfitPreset) ? { preset: value.preset as ProfitPreset } : null;
}

/** The stored terms. Anything an older version or a hand edit left unusable falls back to the default. */
export function parseTerms(raw: string | null): Terms {
  let value: unknown = null;
  try {
    value = JSON.parse(raw ?? 'null');
  } catch {
    /* Not JSON: the defaults. */
  }
  const stored = isRecord(value) ? value : {};
  return {
    direction: parseDirection(stored.direction) ?? DEFAULT_TERMS.direction,
    profit: parseProfit(stored.profit) ?? DEFAULT_TERMS.profit,
  };
}

let active: Terms = DEFAULT_TERMS;
/** Switches the words in use. The store calls it, then re-renders the interface. */
export const activateTerms = (terms: Terms) => {
  active = terms;
};
export const currentTerms = (): Terms => active;

export function directionTerm(side: PositionSide): string {
  const { direction } = active;
  if (direction.preset === 'custom') return side === 'LONG' ? direction.long : direction.short;
  return DIRECTION_PRESETS[direction.preset][side];
}

/** English has no word of its own beside PnL and P&L, so there the local choice is PnL. */
const LOCAL_PROFIT: Record<Locale, string> = { en: 'PnL', 'zh-Hant': '損益', 'zh-Hans': '盈亏', ja: '損益' };
export const localProfitTerm = (locale: Locale): string => LOCAL_PROFIT[locale];

export function profitTerm(locale: Locale): string {
  const { profit } = active;
  if (profit.preset === 'custom') return profit.text;
  return profit.preset === 'local' ? localProfitTerm(locale) : profit.preset;
}

/** The terms as every translated text may use them. */
export const termValues = (locale: Locale) => ({ long: directionTerm('LONG'), short: directionTerm('SHORT'), pnl: profitTerm(locale) });
