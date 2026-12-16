import { Check } from 'lucide-react';
import type { SymbolId } from '@mochiprep/shared';
import { cn } from '@/lib/utils';
import { t } from '@/lib/i18n';

/** The backend refuses more: every pair adds its candles to the one prompt the agent sends. */
export const MAX_AGENT_PAIRS = 10;

const NONE: SymbolId[] = [];

/**
 * Toggles pairs on and off, keeping the order they were picked in; the first is an agent's main
 * pair. `locked` pairs stay on.
 */
export function PairPicker({ options, value, onChange, max = MAX_AGENT_PAIRS, locked = NONE }: Readonly<{ options: SymbolId[]; value: SymbolId[]; onChange(next: SymbolId[]): void; max?: number; locked?: SymbolId[] }>) {
  // A saved pair that is not offered here (an added pair while viewing replay) still shows, so it can be removed.
  const shown = [...options, ...value.filter((s) => !options.includes(s))];
  const full = value.length >= max;
  return (
    <fieldset className="flex flex-wrap gap-1.5" data-testid="pair-picker">
      <legend className="sr-only">{t('Pairs')}</legend>
      {shown.map((symbol) => {
        const on = value.includes(symbol);
        return (
          <button
            key={symbol}
            type="button"
            aria-pressed={on}
            disabled={on ? locked.includes(symbol) : full}
            title={on && locked.includes(symbol) ? t('In use by a replay account, so it is always included.') : undefined}
            onClick={() => onChange(on ? value.filter((s) => s !== symbol) : [...value, symbol])}
            className={cn(
              'num inline-flex items-center gap-1 rounded-md border px-2.5 py-1 text-xs font-medium transition-colors duration-100 disabled:opacity-40',
              on ? 'border-ink-3 bg-surface-3 text-ink' : 'border-line bg-surface text-ink-2 hover:border-ink-3',
            )}
          >
            {on && <Check className="size-3" />}
            {symbol.replace(/USDT$/, '')}
          </button>
        );
      })}
    </fieldset>
  );
}
