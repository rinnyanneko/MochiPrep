import { Check } from 'lucide-react';
import type { ReactNode } from 'react';
import type { AssetKind, SymbolId } from '@mochiprep/shared';
import { assetKindLabel, groupByKind } from '@/lib/assets';
import { cn } from '@/lib/utils';
import { t } from '@/lib/i18n';

const CRYPTO = (): AssetKind => 'CRYPTO';

/** The backend refuses more: every pair adds its candles to the one prompt the agent sends. */
export const MAX_AGENT_PAIRS = 10;

const NONE: SymbolId[] = [];

/** One choice of the picker: a pair, or AUTO before them. */
export function PairButton({ on, disabled, title, onClick, children }: Readonly<{ on: boolean; disabled?: boolean; title?: string; onClick(): void; children: ReactNode }>) {
  return (
    <button
      type="button"
      aria-pressed={on}
      disabled={disabled}
      title={title}
      onClick={onClick}
      className={cn(
        'num inline-flex items-center gap-1 rounded-md border px-2.5 py-1 text-xs font-medium transition-colors duration-100 disabled:opacity-40',
        on ? 'border-ink-3 bg-surface-3 text-ink' : 'border-line bg-surface text-ink-2 hover:border-ink-3',
      )}
    >
      {on && <Check className="size-3" />}
      {children}
    </button>
  );
}

/**
 * Toggles pairs on and off, keeping the order they were picked in; the first is an agent's main
 * pair. `locked` pairs stay on. With stocks or commodities among them, each kind has its own row.
 * `first` goes before the pairs, and stays the same element when `instead` takes their place, so a
 * press on it keeps the focus.
 */
export function PairPicker({ options, value, onChange, max = MAX_AGENT_PAIRS, locked = NONE, kindOf = CRYPTO, first, instead }: Readonly<{ options: SymbolId[]; value: SymbolId[]; onChange(next: SymbolId[]): void; max?: number; locked?: SymbolId[]; kindOf?: (symbol: SymbolId) => AssetKind; first?: ReactNode; instead?: ReactNode }>) {
  // A saved pair that is not offered here (an added pair while viewing replay) still shows, so it can be removed.
  const shown = [...options, ...value.filter((s) => !options.includes(s))];
  const full = value.length >= max;
  const groups = groupByKind(shown, kindOf);
  const button = (symbol: SymbolId) => {
    const on = value.includes(symbol);
    return (
      <PairButton
        key={symbol}
        on={on}
        disabled={on ? locked.includes(symbol) : full}
        title={on && locked.includes(symbol) ? t('In use by a replay account, so it is always included.') : undefined}
        onClick={() => onChange(on ? value.filter((s) => s !== symbol) : [...value, symbol])}
      >
        {symbol.replace(/USDT$/, '')}
      </PairButton>
    );
  };
  if (instead || groups.length <= 1) {
    return (
      <fieldset className={instead ? undefined : 'flex flex-wrap gap-1.5'} data-testid="pair-picker">
        <legend className="sr-only">{t('Pairs')}</legend>
        {first}
        {instead ?? shown.map(button)}
      </fieldset>
    );
  }
  return (
    <fieldset className="space-y-2" data-testid="pair-picker">
      <legend className="sr-only">{t('Pairs')}</legend>
      {first}
      {groups.map((group) => (
        <fieldset key={group.kind} data-testid={`pair-group-${group.kind.toLowerCase()}`}>
          <legend className="mb-1 block text-[11px] font-semibold text-ink-3">{assetKindLabel(group.kind)}</legend>
          <div className="flex flex-wrap gap-1.5">{group.symbols.map(button)}</div>
        </fieldset>
      ))}
    </fieldset>
  );
}
