import type { OrderSide, PositionSide } from '@mochiprep/shared';
import { currentLocale, type Locale } from './i18n';

/**
 * The user's own words for long, short and profit. Display only: the API, the store and the AI
 * prompts keep BUY/SELL and LONG/SHORT.
 */
export type DirectionPreset = 'long-short' | 'buy-sell' | 'local-long-short' | 'local-buy-sell';
export type ProfitPreset = 'PnL' | 'P&L' | 'local';
export type DirectionTerms = { preset: DirectionPreset } | { preset: 'custom'; long: string; short: string };
export type ProfitTerms = { preset: ProfitPreset } | { preset: 'custom'; text: string };
export interface Terms {
  direction: DirectionTerms;
  profit: ProfitTerms;
}

type DirectionWords = Record<PositionSide, string>;
const LONG_SHORT: DirectionWords = { LONG: 'LONG', SHORT: 'SHORT' };
const BUY_SELL: DirectionWords = { LONG: 'BUY', SHORT: 'SELL' };
/** English has no words of its own beside these, so there the local choices are the same ones. */
const LOCAL_LONG_SHORT: Record<Locale, DirectionWords> = { en: LONG_SHORT, 'zh-Hant': { LONG: '做多', SHORT: '做空' }, 'zh-Hans': { LONG: '做多', SHORT: '做空' }, ja: { LONG: 'ロング', SHORT: 'ショート' } };
const LOCAL_BUY_SELL: Record<Locale, DirectionWords> = { en: BUY_SELL, 'zh-Hant': { LONG: '買入', SHORT: '賣出' }, 'zh-Hans': { LONG: '买入', SHORT: '卖出' }, ja: { LONG: '買い', SHORT: '売り' } };
const HELD: DirectionWords = { LONG: '多', SHORT: '空' };
const DIRECTION_WORDS: Record<DirectionPreset, (locale: Locale) => DirectionWords> = {
  'long-short': () => LONG_SHORT,
  'buy-sell': () => BUY_SELL,
  'local-long-short': (locale) => LOCAL_LONG_SHORT[locale],
  'local-buy-sell': (locale) => LOCAL_BUY_SELL[locale],
};
export const directionWords = (preset: DirectionPreset, locale: Locale): DirectionWords => DIRECTION_WORDS[preset](locale);

const isLocal = (preset: string) => preset.startsWith('local-');
/** The choices a language has: English lists no local words, since they would repeat its own. */
export const directionPresets = (locale: Locale): DirectionPreset[] =>
  (Object.keys(DIRECTION_WORDS) as DirectionPreset[]).filter((preset) => locale !== 'en' || !isLocal(preset));
/** The choice as listed in this language: a local one kept from another language is its English pair. */
export const listedDirection = (preset: DirectionTerms['preset'], locale: Locale): DirectionTerms['preset'] =>
  locale === 'en' && isLocal(preset) ? (preset.slice('local-'.length) as DirectionPreset) : preset;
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
  // The local words were once Chinese in every language, and kept under that name.
  if (value.preset === 'han') return { preset: 'local-long-short' };
  return typeof value.preset === 'string' && Object.hasOwn(DIRECTION_WORDS, value.preset) ? { preset: value.preset as DirectionPreset } : null;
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

export function directionTerm(side: PositionSide, locale: Locale = currentLocale()): string {
  const { direction } = active;
  if (direction.preset === 'custom') return side === 'LONG' ? direction.long : direction.short;
  return directionWords(direction.preset, locale)[side];
}

/**
 * The word for a position being opened or closed. Chinese drops 做 there (開多, 平多): 做多 alone
 * means going long, so 平做多 would name both at once.
 */
export function positionTerm(side: PositionSide, locale: Locale = currentLocale()): string {
  return active.direction.preset === 'local-long-short' && locale.startsWith('zh') ? HELD[side] : directionTerm(side, locale);
}

/** An order's own side, when what it does to a position is not said. */
export function orderSideTerm(side: OrderSide, locale: Locale = currentLocale()): string {
  return directionWords(isLocal(active.direction.preset) ? 'local-buy-sell' : 'buy-sell', locale)[side === 'BUY' ? 'LONG' : 'SHORT'];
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
export const termValues = (locale: Locale) => ({ long: directionTerm('LONG', locale), short: directionTerm('SHORT', locale), pnl: profitTerm(locale) });
