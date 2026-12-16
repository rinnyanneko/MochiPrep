import { Plus, RotateCcw, X } from 'lucide-react';
import { useState } from 'react';
import { DEFAULT_SYMBOLS, INSTRUMENTS, isDefaultSymbol, type InstrumentSpecification } from '@mochiprep/shared';
import { api } from '@/lib/api';
import { attempt, useApp, useQuery } from '@/store';
import { Badge, Button, Card, CardHeader, Input } from './ui';
import { t } from '@/lib/i18n';

/** Accepts ada, ADA, ADAUSDT or ADA-USDT-SWAP. */
const normalize = (text: string) => {
  const base = text.trim().toUpperCase().replace(/-USDT(-SWAP)?$/, '').replace(/USDT$/, '');
  return `${base}USDT`;
};

export function PairsCard() {
  const symbols = useApp((s) => s.symbols);
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const { data: available, error } = useQuery(() => api.get<InstrumentSpecification[]>('/instruments/available'), [], ['instruments']);

  const add = async () => {
    setBusy(true);
    const spec = await attempt(() => api.post<InstrumentSpecification>('/instruments', { symbol: normalize(text) }));
    setBusy(false);
    if (spec) {
      setText('');
      useApp.getState().toast('info', t('{symbol} added, up to {maxLeverage}x on OKX.', { symbol: spec.symbol, maxLeverage: spec.maxLeverage }));
    }
  };

  const removed = DEFAULT_SYMBOLS.filter((symbol) => !symbols.includes(symbol));
  const restore = async () => {
    setBusy(true);
    await attempt(async () => {
      for (const symbol of removed) {
        try {
          await api.post('/instruments', { symbol });
        } catch (error) {
          // Back already, from another tab or because an account holds it: that is what was asked.
          const listed = await api.get<InstrumentSpecification[]>('/instruments');
          if (!listed.some((spec) => spec.symbol === symbol)) throw error;
        }
      }
    });
    setBusy(false);
  };

  return (
    <Card>
      <CardHeader
        title={t('Trading pairs')}
        description={t('Add any live USDT crypto perpetual listed on OKX. Added pairs work on Live OKX accounts, not on the replay tape. A pair you remove takes no new orders or agents until you add it again.')}
      />
      <div className="flex flex-wrap gap-1.5 px-5 pb-3" data-testid="pair-list">
        {symbols.map((symbol) => (
          <Badge key={symbol} tone={isDefaultSymbol(symbol) ? undefined : 'accent'} title={t('Up to {maxLeverage}x, min size {minQuantity}', { maxLeverage: INSTRUMENTS[symbol]?.maxLeverage, minQuantity: INSTRUMENTS[symbol]?.minQuantity })}>
            {symbol}
            <button type="button" aria-label={t('Remove {symbol}', { symbol })} onClick={() => attempt(() => api.del(`/instruments/${symbol}`))}>
              <X />
            </button>
          </Badge>
        ))}
      </div>
      <form
        className="flex max-w-xl flex-wrap gap-2 px-5 pb-4"
        onSubmit={(event) => {
          event.preventDefault();
          void add();
        }}
      >
        <Input className="w-40 flex-1" aria-label={t('Pair to add')} list="okx-pairs" value={text} onChange={(e) => setText(e.target.value)} placeholder="ADA" />
        <datalist id="okx-pairs">
          {available?.map((spec) => <option key={spec.symbol} value={spec.symbol} />)}
        </datalist>
        <Button type="submit" disabled={busy || !text.trim()}><Plus /> {t('Add pair')}</Button>
        {removed.length > 0 && <Button disabled={busy} onClick={restore}><RotateCcw /> {t('Restore built-in pairs')}</Button>}
      </form>
      {error && <p className="px-5 pb-4 text-xs text-warn">{t('Could not load the OKX pair list: {error}', { error })}</p>}
    </Card>
  );
}
