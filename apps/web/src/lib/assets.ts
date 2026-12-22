import type { AssetKind, InstrumentSpecification, SymbolId } from '@mochiprep/shared';
import { t } from './i18n';

/** The order the pickers show the kinds in: crypto first, as every list was before stocks. */
const ORDER: AssetKind[] = ['CRYPTO', 'EQUITY', 'COMMODITY'];

/** A spec without a kind is crypto: the server leaves it out for crypto, and older plugins never send it. */
export const assetKindOf = (spec: InstrumentSpecification | undefined): AssetKind => spec?.assetKind ?? 'CRYPTO';

/** The heading of a group of pairs. OKX and Binance do not tell an ETF from a stock, so they share one. */
export function assetKindLabel(kind: AssetKind): string {
  if (kind === 'EQUITY') return t('Stocks and ETFs');
  if (kind === 'COMMODITY') return t('Commodities');
  return t('Crypto');
}

/** The pairs by kind, in the order above, each group keeping the pairs' own order; kinds with no pair are left out. */
export function groupByKind(symbols: readonly SymbolId[], kindOf: (symbol: SymbolId) => AssetKind): { kind: AssetKind; symbols: SymbolId[] }[] {
  return ORDER.map((kind) => ({ kind, symbols: symbols.filter((s) => kindOf(s) === kind) })).filter((g) => g.symbols.length > 0);
}
