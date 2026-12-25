import { Plus, X } from 'lucide-react';
import { useId, useState } from 'react';
import type { AssetKind, AutoPairsSettings, InstrumentSpecification, SymbolId } from '@mochiprep/shared';
import { MAX_AGENT_PAIRS, PairButton, PairPicker } from '@/components/PairPicker';
import { Badge, Button, Field, Input, Select } from '@/components/ui';
import { api } from '@/lib/api';
import { AUTO, pairSymbol, SCAN_HOURS } from '@/lib/auto-pairs';
import { t, tn } from '@/lib/i18n';
import { exchangeName } from '@/lib/venue';
import { useQuery } from '@/store';

type Settings = Readonly<{
  exchange: string;
  /** The pairs on that exchange's list; absent until the lists have loaded. */
  own?: SymbolId[];
  value: AutoPairsSettings;
  onChange(next: AutoPairsSettings): void;
}>;

/** The pairs a scan never picks. */
function NeverChoose({ exchange, own, value, onChange }: Settings) {
  const id = useId();
  const [text, setText] = useState('');
  const [unknown, setUnknown] = useState<string | null>(null);
  const { data, error, reload } = useQuery(
    () => api.get<InstrumentSpecification[]>(`/instruments/available${exchange === 'okx' ? '' : `?exchange=${exchange}`}`).then((specs) => ({ exchange, symbols: specs.map((s) => s.symbol) })),
    [exchange],
    ['instruments'],
  );
  // The last answer stays while another exchange's pairs load. It leaves out the exchange's own list.
  const listed = own && data?.exchange === exchange ? [...new Set([...own, ...data.symbols])] : null;
  const add = () => {
    const symbol = pairSymbol(text);
    // A typo would leave out nothing, unseen, or have the agent refused after its account was made.
    if (!listed?.includes(symbol)) return setUnknown(symbol);
    setText('');
    setUnknown(null);
    if (!value.exclude.includes(symbol)) onChange({ ...value, exclude: [...value.exclude, symbol] });
  };
  return (
    <div className="sm:col-span-2">
      <span className="mb-1 block text-xs font-medium text-ink-2">{t('Never choose')}</span>
      <form
        className="flex max-w-sm gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (listed && text.trim()) add();
        }}
      >
        <Input className="w-32 flex-1" aria-label={t('Pair never to choose')} list={id} value={text} onChange={(e) => { setText(e.target.value); setUnknown(null); }} placeholder="ADA" />
        <datalist id={id}>{listed?.map((symbol) => <option key={symbol} value={symbol} />)}</datalist>
        <Button type="submit" disabled={!listed || !text.trim()}><Plus /> {t('Add pair')}</Button>
      </form>
      {!listed && error && <span className="mt-1 block text-[11px] wrap-anywhere text-down" role="alert">{error} <Button size="sm" onClick={reload}>{t('Retry')}</Button></span>}
      {unknown && <span className="mt-1 block text-[11px] text-warn" role="alert">{t('{name} does not list {symbol}.', { name: exchangeName(exchange), symbol: unknown })}</span>}
      {value.exclude.length > 0 && (
        <div className="mt-2 flex flex-wrap gap-1.5" data-testid="never-choose">
          {value.exclude.map((symbol) => (
            <Badge key={symbol}>
              {symbol}
              <button type="button" aria-label={t('Remove {symbol}', { symbol })} onClick={() => onChange({ ...value, exclude: value.exclude.filter((s) => s !== symbol) })}><X /></button>
            </Badge>
          ))}
        </div>
      )}
    </div>
  );
}

/**
 * The pairs of the agent form: the picker with AUTO before the pairs, or AUTO's settings in their
 * place. `blocked` is why AUTO cannot be turned on here.
 */
export function AgentPairs({ auto, onAuto, blocked, options, symbols, onSymbols, kindOf, exchange, own, value, onChange }: Settings & Readonly<{
  auto: boolean;
  onAuto(on: boolean): void;
  blocked?: string;
  options: SymbolId[];
  symbols: SymbolId[];
  onSymbols(next: SymbolId[]): void;
  kindOf(symbol: SymbolId): AssetKind;
}>) {
  const label = auto ? t('Pairs (chosen by the agent)') : t('Pairs ({count} of up to {max})', { count: symbols.length, max: MAX_AGENT_PAIRS });
  const settings = (
    <div className="mt-3 grid gap-3 sm:grid-cols-2">
      <Field label={t('At most')}>
        <Select value={value.maxPairs} onChange={(e) => onChange({ ...value, maxPairs: Number(e.target.value) })}>
          {Array.from({ length: MAX_AGENT_PAIRS }, (_, i) => <option key={i + 1} value={i + 1}>{tn('{n} pair', '{n} pairs', i + 1)}</option>)}
        </Select>
      </Field>
      <Field label={t('Look again every')}>
        <Select value={value.scanHours} onChange={(e) => onChange({ ...value, scanHours: Number(e.target.value) as AutoPairsSettings['scanHours'] })}>
          {SCAN_HOURS.map((hours) => <option key={hours} value={hours}>{tn('{n} hour', '{n} hours', hours)}</option>)}
        </Select>
      </Field>
      <NeverChoose exchange={exchange} own={own} value={value} onChange={onChange} />
    </div>
  );
  return (
    <>
      <span className="mb-1 block text-xs font-semibold text-ink-2">{label}</span>
      <PairPicker
        first={<PairButton on={auto} disabled={!!blocked} title={blocked} onClick={() => onAuto(!auto)}>{AUTO}</PairButton>}
        instead={auto ? settings : undefined}
        options={options}
        value={symbols}
        onChange={onSymbols}
        kindOf={kindOf}
      />
    </>
  );
}
