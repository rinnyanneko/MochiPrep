import { afterEach, describe, expect, it } from 'vitest';
import type { OrderEffect, OrderSide } from '@mochiprep/shared';
import { actionLabel, closingEffect, sideLabel } from '../src/lib/effect';
import { activate, type Catalog, type Locale } from '../src/lib/i18n';
import ja from '../src/locales/ja.json';
import zhHant from '../src/locales/zh-Hant.json';
import { activateTerms, customDirection, DEFAULT_TERMS, directionPresets, directionWords, listedDirection, parseTerms, profitTerm, type DirectionTerms } from '../src/lib/terms';

afterEach(() => {
  activate('en', {});
  activateTerms(DEFAULT_TERMS);
});

describe('parseTerms', () => {
  it.each([null, '', 'not json', '[]', '7', '{"direction":{"preset":"toString"},"profit":{"preset":"x"}}', '{"direction":{"preset":{"toString":null}}}', '{"direction":{"preset":["han"]}}', '{"direction":{"preset":"custom","long":"","short":"S"}}'])(
    'reads %j as the defaults',
    (raw) => expect(parseTerms(raw)).toEqual(DEFAULT_TERMS),
  );
  it('keeps the half that is usable, and an older choice of 多/空 as the local words for it', () => {
    expect(parseTerms('{"direction":{"preset":"han"},"profit":{"preset":"custom","text":"   "}}')).toEqual({ direction: { preset: 'local-long-short' }, profit: { preset: 'PnL' } });
  });
});

describe('customDirection', () => {
  it('trims, and counts characters rather than UTF-16 units', () => {
    expect(customDirection(' Up ', '🐻'.repeat(12))).toEqual({ preset: 'custom', long: 'Up', short: '🐻'.repeat(12) });
  });
  it.each([['', 'S'], ['L', ' '], ['Same', 'same'], ['x'.repeat(13), 'S']])('refuses %j and %j', (long, short) => {
    expect(customDirection(long, short)).toBeNull();
  });
});

describe('sideLabel', () => {
  const cases: [OrderSide, OrderEffect | undefined][] = [
    ['BUY', 'OPEN'], ['SELL', 'CLOSE'], ['SELL', 'OPEN'], ['BUY', 'CLOSE'], ['SELL', 'CLOSE_AND_OPEN'], ['BUY', 'CLOSE_AND_OPEN'], ['SELL', undefined],
  ];
  const custom: DirectionTerms = { preset: 'custom', long: 'Up', short: 'Down' };
  it.each<[string, Locale, Catalog, DirectionTerms, string[]]>([
    ['English LONG/SHORT', 'en', {}, { preset: 'long-short' }, ['OPEN LONG', 'CLOSE LONG', 'OPEN SHORT', 'CLOSE SHORT', 'CLOSE LONG → OPEN SHORT', 'CLOSE SHORT → OPEN LONG', 'SELL']],
    ['English BUY/SELL', 'en', {}, { preset: 'buy-sell' }, ['BUY · open', 'SELL · close', 'SELL · open', 'BUY · close', 'SELL · close + open', 'BUY · close + open', 'SELL']],
    ['English custom', 'en', {}, custom, ['OPEN Up', 'CLOSE Up', 'OPEN Down', 'CLOSE Down', 'CLOSE Up → OPEN Down', 'CLOSE Down → OPEN Up', 'SELL']],
    ['Chinese 多/空', 'zh-Hant', zhHant, { preset: 'local-long-short' }, ['開多', '平多', '開空', '平空', '平多 → 開空', '平空 → 開多', '賣出']],
    ['Japanese local words', 'ja', ja, { preset: 'local-long-short' }, ['新規ロング', '決済ロング', '新規ショート', '決済ショート', '決済ロング → 新規ショート', '決済ショート → 新規ロング', '売り']],
    ['Chinese 買入/賣出', 'zh-Hant', zhHant, { preset: 'local-buy-sell' }, ['買入 · 開倉', '賣出 · 平倉', '賣出 · 開倉', '買入 · 平倉', '賣出 · 平倉 + 開倉', '買入 · 平倉 + 開倉', '賣出']],
    ['English local words', 'en', {}, { preset: 'local-long-short' }, ['OPEN LONG', 'CLOSE LONG', 'OPEN SHORT', 'CLOSE SHORT', 'CLOSE LONG → OPEN SHORT', 'CLOSE SHORT → OPEN LONG', 'SELL']],
    ['Chinese LONG/SHORT', 'zh-Hant', zhHant, { preset: 'long-short' }, ['開倉 LONG', '平倉 LONG', '開倉 SHORT', '平倉 SHORT', '平倉 LONG → 開倉 SHORT', '平倉 SHORT → 開倉 LONG', 'SELL']],
    ['Japanese BUY/SELL', 'ja', ja, { preset: 'buy-sell' }, ['BUY · 新規', 'SELL · 決済', 'SELL · 新規', 'BUY · 決済', 'SELL · 決済 + 新規', 'BUY · 決済 + 新規', 'SELL']],
  ])('%s names the position an order touches', (_name, locale, catalog, direction, expected) => {
    activate(locale, catalog);
    activateTerms({ ...DEFAULT_TERMS, direction });
    expect(cases.map(([side, effect]) => sideLabel(side, effect))).toEqual(expected);
  });
});

describe('closingEffect', () => {
  const long = { side: 'LONG', quantity: '0.1' } as const;
  it.each([
    ['nothing held', { side: 'SELL', quantity: 0.1 }, undefined, null],
    ['adding', { side: 'BUY', quantity: 0.1 }, long, null],
    ['a part', { side: 'SELL', quantity: 0.04 }, long, 'CLOSE'],
    ['all of it', { side: 'SELL', quantity: '0.1' }, long, 'CLOSE'],
    ['more than is held', { side: 'SELL', quantity: 0.2 }, long, 'CLOSE_AND_OPEN'],
    ['more, but reduce-only', { side: 'SELL', quantity: 0.2, reduceOnly: true }, long, 'CLOSE'],
    ['a buy against a short', { side: 'BUY', quantity: 0.1 }, { side: 'SHORT', quantity: '0.1' }, 'CLOSE'],
  ] as const)('%s', (_name, order, held, expected) => expect(closingEffect(order, held)).toBe(expected));
});

it('offers the words each language has', () => {
  const offered = (locale: Locale) => directionPresets(locale).map((preset) => Object.values(directionWords(preset, locale)).join('/'));
  expect(offered('en')).toEqual(['LONG/SHORT', 'BUY/SELL']);
  expect(offered('zh-Hant')).toEqual(['LONG/SHORT', 'BUY/SELL', '做多/做空', '買入/賣出']);
  expect(offered('zh-Hans')).toEqual(['LONG/SHORT', 'BUY/SELL', '做多/做空', '买入/卖出']);
  expect(offered('ja')).toEqual(['LONG/SHORT', 'BUY/SELL', 'ロング/ショート', '買い/売り']);
  expect([listedDirection('local-buy-sell', 'en'), listedDirection('local-buy-sell', 'ja'), listedDirection('custom', 'en')]).toEqual(['buy-sell', 'local-buy-sell', 'custom']);
});

it('has no local word for PnL in English', () => {
  activateTerms({ ...DEFAULT_TERMS, profit: { preset: 'local' } });
  expect([profitTerm('en'), profitTerm('zh-Hans')]).toEqual(['PnL', '盈亏']);
});

it("names an AI's action in the user's terms", () => {
  activate('zh-Hant', zhHant);
  activateTerms({ ...DEFAULT_TERMS, direction: { preset: 'local-long-short' } });
  expect([actionLabel('LONG'), actionLabel('CLOSE'), actionLabel('HOLD')]).toEqual(['做多', '平倉', '觀望']);
});
