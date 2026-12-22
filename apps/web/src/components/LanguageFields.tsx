import { useState } from 'react';
import { Badge, Field, Input, Select } from '@/components/ui';
import { sideLabel } from '@/lib/effect';
import { LOCALE_NAMES, LOCALES, t, type Locale } from '@/lib/i18n';
import { cleanTerm, customDirection, directionPresets, directionTerm, directionWords, listedDirection, localProfitTerm, positionTerm, PROFIT_PRESETS, profitTerm, TERM_MAX, type DirectionPreset, type ProfitPreset } from '@/lib/terms';
import { attempt, useApp } from '@/store';

/** The language and the user's own trading terms, inside Settings > Display. */
export function LanguageFields() {
  const locale = useApp((s) => s.locale);
  const { direction, profit } = useApp((s) => s.terms);
  const { setLocale, setTerms } = useApp.getState();
  // What is typed, kept apart from the terms in use: a half-typed word is never applied.
  const [long, setLong] = useState(directionTerm('LONG'));
  const [short, setShort] = useState(directionTerm('SHORT'));
  const [pnl, setPnl] = useState(profitTerm(locale));

  const pickDirection = (preset: DirectionPreset | 'custom') => {
    if (preset !== 'custom') return setTerms({ ...useApp.getState().terms, direction: { preset } });
    // Words for an order's side would name a position wrongly: "CLOSE BUY".
    const from = direction.preset.endsWith('buy-sell') ? directionWords('long-short', locale) : { LONG: positionTerm('LONG'), SHORT: positionTerm('SHORT') };
    typeDirection(from.LONG, from.SHORT);
  };
  const typeDirection = (nextLong: string, nextShort: string) => {
    setLong(nextLong);
    setShort(nextShort);
    const next = customDirection(nextLong, nextShort);
    if (next) setTerms({ ...useApp.getState().terms, direction: next });
  };
  const typeProfit = (value: string) => {
    setPnl(value);
    const text = cleanTerm(value);
    if (text) setTerms({ ...useApp.getState().terms, profit: { preset: 'custom', text } });
  };
  const pickProfit = (preset: ProfitPreset | 'custom') => {
    if (preset === 'custom') typeProfit(profitTerm(locale));
    else setTerms({ ...useApp.getState().terms, profit: { preset } });
  };

  return (
    <div className="grid gap-4 px-5 pb-4 sm:grid-cols-2">
      <Field label={t('Language')} hint={t('Messages from the backend, alerts and the desktop launcher stay in English.')} className="sm:col-span-2">
        <Select value={locale} onChange={(e) => void attempt(() => setLocale(e.target.value as Locale))} data-testid="language">
          {LOCALES.map((value) => <option key={value} value={value} lang={value}>{LOCALE_NAMES[value]}</option>)}
        </Select>
      </Field>
      <div className="space-y-2">
        <Field label={t('Words for direction')}>
          <Select value={listedDirection(direction.preset, locale)} onChange={(e) => pickDirection(e.target.value as DirectionPreset | 'custom')} data-testid="direction-terms">
            {directionPresets(locale).map((preset) => {
              const words = directionWords(preset, locale);
              return <option key={preset} value={preset}>{words.LONG} / {words.SHORT}</option>;
            })}
            <option value="custom">{t('Custom')}</option>
          </Select>
        </Field>
        {direction.preset === 'custom' && <>
          <div className="grid grid-cols-2 gap-2">
            <Field label={t('Buying side')}><Input value={long} onChange={(e) => typeDirection(e.target.value, short)} data-testid="term-long" /></Field>
            <Field label={t('Selling side')}><Input value={short} onChange={(e) => typeDirection(long, e.target.value)} data-testid="term-short" /></Field>
          </div>
          {!customDirection(long, short) && <p role="alert" className="text-[11px] text-down">{t('Enter two different words of up to {count} characters. The last valid words stay in use.', { count: TERM_MAX })}</p>}
        </>}
      </div>
      <div className="space-y-2">
        <Field label={t('Word for profit and loss')}>
          <Select value={profit.preset === 'local' && locale === 'en' ? 'PnL' : profit.preset} onChange={(e) => pickProfit(e.target.value as ProfitPreset | 'custom')} data-testid="profit-term">
            {PROFIT_PRESETS.filter((preset) => preset !== 'local' || locale !== 'en').map((preset) => <option key={preset} value={preset}>{preset === 'local' ? localProfitTerm(locale) : preset}</option>)}
            <option value="custom">{t('Custom')}</option>
          </Select>
        </Field>
        {profit.preset === 'custom' && <>
          <Field label={t('Your word')}><Input value={pnl} onChange={(e) => typeProfit(e.target.value)} data-testid="term-pnl" /></Field>
          {!cleanTerm(pnl) && <p role="alert" className="text-[11px] text-down">{t('Enter a word of up to {count} characters. The last valid word stays in use.', { count: TERM_MAX })}</p>}
        </>}
      </div>
      <div className="space-y-2 sm:col-span-2" data-testid="terms-preview">
        <div className="flex flex-wrap items-center gap-2 text-xs text-ink-2">
          {t('Buy to open')} <Badge tone="up">{sideLabel('BUY', 'OPEN')}</Badge>
          {t('Sell to close it')} <Badge tone="down">{sideLabel('SELL', 'CLOSE')}</Badge>
          {t('Result')} <Badge>{t('Net {pnl}')}</Badge>
        </div>
        <p className="text-[11px] text-ink-3">{t('These words change what you see, never an order, stored data or what the AI reads.')}</p>
      </div>
    </div>
  );
}
