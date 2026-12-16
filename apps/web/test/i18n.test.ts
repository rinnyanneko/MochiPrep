import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { activate, detectLocale, joinList, rich, t, tc, tn } from '../src/lib/i18n';
import { activateTerms, DEFAULT_TERMS } from '../src/lib/terms';

afterEach(() => {
  activate('en', {});
  activateTerms(DEFAULT_TERMS);
});

describe('detectLocale', () => {
  it.each([
    ['ja', ['en-US'], 'ja'],
    [null, ['zh-TW', 'en'], 'zh-Hant'],
    [null, ['zh-HK'], 'zh-Hant'],
    [null, ['zh-Hans-HK'], 'zh-Hans'],
    [null, ['zh-CN'], 'zh-Hans'],
    [null, ['zh'], 'zh-Hans'],
    [null, ['fr-FR', 'ja-JP'], 'ja'],
    [null, ['en-GB', 'ja'], 'en'],
    [null, ['fr-FR'], 'en'],
    ['klingon', ['ja'], 'ja'],
    [null, [], 'en'],
  ])('stored %s with browser %j is %s', (stored, browser, expected) => {
    expect(detectLocale(stored, browser)).toBe(expected);
  });
});

describe('t', () => {
  it('translates, and shows English for what a catalog lacks', () => {
    activate('ja', { Save: '保存' });
    expect(t('Save')).toBe('保存');
    expect(t('Not in any catalog')).toBe('Not in any catalog');
  });
  it('shows a value that looks like a placeholder as typed', () => {
    expect(t('Delete {name}', { name: '{pnl} bot' })).toBe('Delete {pnl} bot');
  });
  it('shows an unknown value as a dash and leaves an unknown name alone', () => {
    expect(t('{a} {b}', { a: null })).toBe('– {b}');
  });
  it("fills the user's terms by itself", () => {
    activateTerms({ direction: { preset: 'local-long-short' }, profit: { preset: 'local' } });
    activate('zh-Hans', { 'Net {pnl}': '净 {pnl}' });
    expect([t('Net {pnl}'), t('Review {long}')]).toEqual(['净盈亏', 'Review 做多']);
    activateTerms(DEFAULT_TERMS);
    expect(t('Net {pnl}')).toBe('净 PnL');
  });
  it('joins a rare Han character, which is two units of the string, like any other', () => {
    activateTerms({ direction: { preset: 'long-short' }, profit: { preset: 'custom', text: '𠮷' } });
    activate('zh-Hant', { 'Net {pnl}': '淨 {pnl}', '{pnl} today': '{pnl} 今日' });
    expect([t('Net {pnl}'), t('{pnl} today')]).toEqual(['淨𠮷', '𠮷今日']);
    activateTerms(DEFAULT_TERMS);
  });
  it('keeps two meanings of one English word apart', () => {
    activate('zh-Hant', { Close: '關閉', 'position|Close': '平倉' });
    expect([t('Close'), tc('position', 'Close')]).toEqual(['關閉', '平倉']);
  });
  it('counts in English and in a language with one form', () => {
    const agents = (n: number) => tn('{n} agent', '{n} agents', n);
    expect([agents(0), agents(1), agents(2)]).toEqual(['0 agents', '1 agent', '2 agents']);
    activate('ja', { '{n} agents': '{n} 件' });
    expect([agents(1), agents(2)]).toEqual(['1 件', '2 件']);
  });
  it('joins lists as the language does', () => {
    expect(joinList(['OKX', 'Bybit', 'Binance'])).toBe('OKX, Bybit and Binance');
    activate('ja', {});
    expect(joinList(['OKX', 'Bybit'])).toBe('OKX、Bybit');
  });
  it('places elements where the translation puts them', async () => {
    const { renderToStaticMarkup } = await import('react-dom/server');
    activate('ja', { '{a} then {b}': '{b}の前に{a}' });
    expect(renderToStaticMarkup(rich('{a} then {b}', { a: 'A', b: 'B' }) as never)).toBe('Bの前にA');
  });
});

describe('the stored choices', () => {
  const saved = new Map<string, string>();
  const root = { lang: 'en', dataset: {}, style: { setProperty() {}, removeProperty() {} }, classList: { toggle() {} } };
  beforeEach(() => {
    saved.clear();
    vi.resetModules();
    vi.stubGlobal('location', { hash: '' });
    vi.stubGlobal('localStorage', { getItem: (k: string) => saved.get(k) ?? null, setItem: (k: string, v: string) => void saved.set(k, v) });
    vi.stubGlobal('document', { documentElement: root });
    vi.stubGlobal('navigator', { languages: ['zh-TW'] });
  });
  afterEach(() => {
    vi.doUnmock('../src/lib/i18n');
    vi.unstubAllGlobals();
  });

  it('follow the browser without storing it, then keep a choice across a reload', async () => {
    let { restoreLanguage, useApp } = await import('../src/store');
    await restoreLanguage();
    expect([useApp.getState().locale, root.lang, saved.has('mochi.locale')]).toEqual(['zh-Hant', 'zh-Hant', false]);
    await useApp.getState().setLocale('ja');
    useApp.getState().setTerms({ direction: { preset: 'custom', long: 'Up', short: 'Down' }, profit: { preset: 'P&L' } });

    vi.resetModules();
    ({ restoreLanguage, useApp } = await import('../src/store'));
    await restoreLanguage();
    expect(useApp.getState().locale).toBe('ja');
    expect(useApp.getState().terms).toEqual({ direction: { preset: 'custom', long: 'Up', short: 'Down' }, profit: { preset: 'P&L' } });
  });

  it('end on the last language picked, whichever loads first', async () => {
    const { useApp } = await import('../src/store');
    await Promise.all([useApp.getState().setLocale('ja'), useApp.getState().setLocale('en')]);
    expect([useApp.getState().locale, saved.get('mochi.locale')]).toEqual(['en', 'en']);
  });

  it('keep the old language when the new one cannot load', async () => {
    vi.doMock('../src/lib/i18n', async (original) => ({
      ...(await original<typeof import('../src/lib/i18n')>()),
      loadCatalog: () => Promise.reject(new Error('offline')),
    }));
    const { useApp } = await import('../src/store');
    await expect(useApp.getState().setLocale('ja')).rejects.toThrow('offline');
    expect([useApp.getState().locale, saved.has('mochi.locale')]).toEqual(['en', false]);
  });
});
