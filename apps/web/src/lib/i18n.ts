import { Fragment, createElement, type ReactNode } from 'react';
import { termValues } from './terms';

/**
 * The interface's languages. The English text in the code is the key: a string a catalog does not
 * hold shows in English by itself, so a missing translation is never a blank or a code name.
 */
export const LOCALES = ['en', 'zh-Hant', 'zh-Hans', 'ja'] as const;
export type Locale = (typeof LOCALES)[number];
/** Each language in its own words, so it can be found by someone who cannot read the current one. */
export const LOCALE_NAMES: Record<Locale, string> = { en: 'English', 'zh-Hant': '繁體中文', 'zh-Hans': '简体中文', ja: '日本語' };

export type Catalog = Readonly<Record<string, string>>;
/** A value that is not known shows as the dash the tables use. */
type Values = Readonly<Record<string, string | number | null | undefined>>;

const isLocale = (value: unknown): value is Locale => LOCALES.includes(value as Locale);

function localeOfTag(tag: string): Locale | null {
  const [language, ...rest] = tag.toLowerCase().split('-');
  if (language === 'en' || language === 'ja') return language;
  if (language !== 'zh') return null;
  // A script says more than a region: zh-Hans-HK is Simplified.
  if (rest.includes('hans')) return 'zh-Hans';
  return rest.some((part) => ['hant', 'tw', 'hk', 'mo'].includes(part)) ? 'zh-Hant' : 'zh-Hans';
}

/** The stored choice, else the first browser language the interface has, else English. */
export function detectLocale(stored: string | null, browser: readonly string[]): Locale {
  if (isLocale(stored)) return stored;
  for (const tag of browser) {
    const found = localeOfTag(tag);
    if (found) return found;
  }
  return 'en';
}

/** Each catalog is its own chunk, so only the language in use is downloaded. */
const LOADERS: Record<Exclude<Locale, 'en'>, () => Promise<{ default: Catalog }>> = {
  'zh-Hant': () => import('../locales/zh-Hant.json'),
  'zh-Hans': () => import('../locales/zh-Hans.json'),
  ja: () => import('../locales/ja.json'),
};
export const loadCatalog = async (locale: Locale): Promise<Catalog> => (locale === 'en' ? {} : (await LOADERS[locale]()).default);

let active: Locale = 'en';
let catalog: Catalog = {};

/** Switches what `t` answers. The store calls it, then re-renders the interface. */
export function activate(locale: Locale, next: Catalog) {
  active = locale;
  catalog = next;
}
export const currentLocale = (): Locale => active;

const CJK = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u;
const bothCjk = (a: string | undefined, b: string | undefined) => CJK.test(a ?? '') && CJK.test(b ?? '');

// One pass over the text, so a value that itself holds `{name}` is shown as typed.
const fill = (text: string, values: Values | undefined) => {
  const terms: Values = termValues(active);
  const all: Values = { ...terms, ...values };
  return text.replace(/( ?)\{(\w+)\}( ?)/g, (whole: string, before: string, name: string, after: string, at: number) => {
    if (!(name in all)) return whole;
    const value = String(all[name] ?? '–');
    if (!(name in terms)) return before + value + after;
    // Whole characters: a rare Han character is two units of the string.
    const letters = [...value];
    // Catalogs space the terms for "淨 PnL"; a Chinese or Japanese word joins on: 淨損益.
    return (bothCjk(text[at - 1], letters[0]) ? '' : before) + value + (bothCjk(letters.at(-1), text[at + whole.length]) ? '' : after);
  });
};

/**
 * The text in the current language, with `{name}` filled from `values`. `{long}`, `{short}` and
 * `{pnl}` are the user's own words for those terms and need not be passed.
 */
export const t = (text: string, values?: Values): string => fill(catalog[text] ?? text, values);

/** `t` for English text that means two things, such as "Close" a dialog and "Close" a position. */
export const tc = (context: string, text: string, values?: Values): string => fill(catalog[`${context}|${text}`] ?? text, values);

/** `t` for a counted thing; `{n}` is the count. Catalogs hold `other`, as their languages have one form. */
export function tn(one: string, other: string, n: number, values?: Values): string {
  const english = new Intl.PluralRules('en').select(n) === 'one' ? one : other;
  return fill(catalog[other] ?? english, { n, ...values });
}

/** Marks text that is translated later, where it is shown: a table of labels is built once, before any language loads. */
export const msg = (text: string): string => text;

/** `t` with elements for some of the `{name}`s, so a translation can move them in the sentence. */
export function rich(text: string, values: Readonly<Record<string, ReactNode>>): ReactNode {
  const parts = (catalog[text] ?? text).split(/\{(\w+)\}/);
  const terms: Values = termValues(active);
  // Odd parts are the names, as `split` keeps its capture group.
  return parts.map((part, i) => {
    if (i % 2 === 0) return part;
    return createElement(Fragment, { key: i }, part in values ? values[part] : (terms[part] ?? `{${part}}`));
  });
}

/** "OKX, Bybit and Binance", as the current language joins a list. en-GB has no comma before "and". */
export const joinList = (items: readonly string[]): string =>
  new Intl.ListFormat(active === 'en' ? 'en-GB' : active, { type: 'conjunction' }).format(items);
