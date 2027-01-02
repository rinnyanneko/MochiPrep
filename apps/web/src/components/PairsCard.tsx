import { Plus, RotateCcw, X } from 'lucide-react';
import { useState } from 'react';
import { DEFAULT_SYMBOLS, INSTRUMENTS, isDefaultSymbol, type ExchangePluginList, type InstrumentSpecification } from '@mochiprep/shared';
import { api } from '@/lib/api';
import { attempt, useApp, useAssetKinds, useExchangeInstruments, usePairLists, usePendingInstruments, useQuery, type PairList } from '@/store';
import { AUTO, pairSymbol } from '@/lib/auto-pairs';
import { assetKindLabel, assetKindOf, groupByKind } from '@/lib/assets';
import { Badge, Button, Card, CardHeader, Input, Segmented } from './ui';
import { t } from '@/lib/i18n';

export function PairsCard() {
  const shared = useApp((s) => s.symbols);
  const lists = usePairLists() ?? [];
  const [picked, setPicked] = useState('okx');
  // Back to OKX when the picked exchange's plugin was removed.
  const own = lists.find((l) => l.exchange === picked && l.exchange !== 'okx');
  const exchange = own?.exchange ?? 'okx';
  const name = own?.name ?? 'OKX';
  const symbols = own?.symbols ?? shared;
  const byAgent = lists.find((l) => l.exchange === exchange)?.agentAdded ?? [];
  const on = own ? `?exchange=${exchange}` : '';
  const { specs: ownSpecs } = useExchangeInstruments(own?.exchange);
  const { pending } = usePendingInstruments(own?.exchange);
  const specs = own ? ownSpecs : INSTRUMENTS;
  const kindOf = useAssetKinds(exchange);
  const groups = groupByKind(symbols, kindOf);
  const { data: plugins } = useQuery(() => api.get<ExchangePluginList>('/exchange-plugins'), [], ['exchange']);
  const plugin = plugins?.installed.find((p) => p.id === exchange);
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const { data: loaded, error } = useQuery(() => api.get<InstrumentSpecification[]>(`/instruments/available${on}`).then((found) => ({ exchange, found })), [on], ['instruments']);
  // The last answer stays while another exchange's list loads.
  const available = loaded?.exchange === exchange ? loaded.found : undefined;

  const add = async () => {
    const typed = text;
    setBusy(true);
    const spec = await attempt(() => api.post<InstrumentSpecification>(`/instruments${on}`, { symbol: pairSymbol(text) }));
    setBusy(false);
    if (spec) {
      // Another exchange may have been picked and a pair typed there meanwhile.
      setText((now) => (now === typed ? '' : now));
      useApp.getState().toast('info', spec.maxLeverage > 0
        ? t('{symbol} added, up to {maxLeverage}x on {name}.', { symbol: spec.symbol, maxLeverage: spec.maxLeverage, name })
        : t('{symbol} added on {name}.', { symbol: spec.symbol, name }));
    }
  };

  // Another exchange may not list every built-in pair.
  const removed = DEFAULT_SYMBOLS.filter((symbol) => !symbols.includes(symbol) && (!own || available?.some((spec) => spec.symbol === symbol)));
  const restore = async () => {
    setBusy(true);
    await attempt(async () => {
      for (const symbol of removed) {
        try {
          await api.post(`/instruments${on}`, { symbol });
        } catch (error) {
          // Back already, from another tab or because an account holds it: that is what was asked.
          const now = await api.get<PairList[]>('/instruments/lists');
          if (!now.find((l) => l.exchange === exchange)?.symbols.includes(symbol)) throw error;
        }
      }
    });
    setBusy(false);
  };

  return (
    <Card>
      <CardHeader
        title={t('Trading pairs')}
        description={t('Each exchange has its own list, added from its own contracts. To replay a pair, choose it in the replay data. A pair you remove takes no new orders or agents on that exchange until you add it again.')}
      />
      {lists.length > 1 && (
        <div className="px-5 pb-3">
          <Segmented label={t('Exchange')} value={exchange} onChange={(next) => { setPicked(next); setText(''); }} options={lists.map((l) => ({ value: l.exchange, label: l.name }))} />
        </div>
      )}
      <div className="space-y-2 px-5 pb-3" data-testid="pair-list">
        {groups.map((group) => (
          <fieldset key={group.kind}>
            {/* One kind needs no heading on screen, but the group keeps its name. */}
            <legend className={groups.length > 1 ? 'mb-1 block text-[11px] font-semibold text-ink-3' : 'sr-only'}>{assetKindLabel(group.kind)}</legend>
            <div className="flex flex-wrap gap-1.5">
              {group.symbols.map((symbol) => (
                <Badge key={symbol} tone={isDefaultSymbol(symbol) ? undefined : 'accent'} title={specs?.[symbol] ? t('Up to {maxLeverage}x, min size {minQuantity}', { maxLeverage: specs[symbol].maxLeverage, minQuantity: specs[symbol].minQuantity }) : pending[symbol]?.notTradable}>
                  {symbol}
                  {byAgent.includes(symbol) && <span className="text-ink-3" title={t('Added by an agent. It leaves the list once nothing uses it, unless you add it yourself.')}>{AUTO}</span>}
                  <button type="button" aria-label={t('Remove {symbol}', { symbol })} onClick={() => attempt(() => api.del(`/instruments/${symbol}${on}`))}>
                    <X />
                  </button>
                </Badge>
              ))}
            </div>
          </fieldset>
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
          {available?.map((spec) => <option key={spec.symbol} value={spec.symbol} label={assetKindOf(spec) === 'CRYPTO' ? undefined : `${spec.symbol} · ${assetKindLabel(assetKindOf(spec))}`} />)}
        </datalist>
        <Button type="submit" disabled={busy || !text.trim()}><Plus /> {t('Add pair')}</Button>
        {removed.length > 0 && <Button disabled={busy} onClick={restore}><RotateCcw /> {t('Restore built-in pairs')}</Button>}
      </form>
      {plugin?.update && (
        <p className="px-5 pb-4 text-xs text-warn" data-testid="pairs-plugin-update">
          {t('The {name} plugin {installed} reads this exchange\'s pairs. Version {version} is available above and may list more.', { name, installed: plugin.version, version: plugin.update.version })}
        </p>
      )}
      {Object.keys(pending).length > 0 && (
        <p className="px-5 pb-4 text-xs text-warn" data-testid="pairs-need-brackets">
          {t('{name} tells its leverage limits only to a connected account, so {count} of these pairs cannot open a position yet. Connect a {name} account to read them.', { name, count: Object.keys(pending).length })}
        </p>
      )}
      {exchange === 'binance' && groups.some((g) => g.kind !== 'CRYPTO') && (
        <p className="px-5 pb-4 text-xs text-ink-3" data-testid="binance-tradfi-agreement">
          {t('Binance trades stock and commodity pairs only once you have signed its TradFi agreement on Binance. MochiPrep never signs it for you.')}
        </p>
      )}
      {error && <p className="px-5 pb-4 text-xs text-warn">{t('Could not load the {name} pair list: {error}', { name, error })}</p>}
    </Card>
  );
}
