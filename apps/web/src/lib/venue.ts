import type { AccountVenue, ExchangePluginList } from '@mochiprep/shared';

/** The lowercase exchange id an account's venue belongs to: the route segment and the plugin id. Null for paper. */
export function exchangeIdOf(venue: AccountVenue): string | null {
  return venue === 'PAPER' ? null : venue.slice(0, venue.indexOf('_')).toLowerCase();
}

/** Real money, on any exchange. */
export const isLiveVenue = (venue: AccountVenue | undefined): boolean => venue?.endsWith('_LIVE') ?? false;

/** The exchange's name as the badges and pickers say it. */
const EXCHANGE_NAMES: Record<string, string> = { okx: 'OKX', bybit: 'Bybit', binance: 'Binance' };
export const exchangeName = (id: string): string => EXCHANGE_NAMES[id] ?? id;

/**
 * The names of the exchanges these venues belong to, OKX first, as "OKX and Bybit". Paper has
 * none; with none (or `withOkx`, for text about OKX's public data too) OKX is named, as the texts
 * always did.
 */
export function exchangeNames(venues: readonly AccountVenue[], withOkx = false): string {
  const ids = new Set(venues.map(exchangeIdOf).filter((id): id is string => id !== null));
  if (withOkx || ids.size === 0) ids.add('okx');
  const sorted = [...ids].sort((a, b) => Number(b === 'okx') - Number(a === 'okx') || a.localeCompare(b));
  const names = sorted.map(exchangeName);
  return names.length > 2 ? `${names.slice(0, -1).join(', ')} and ${names.at(-1)}` : names.join(' and ');
}

/** The short badge text of a demo venue: `OKX demo`, `Bybit Demo`. OKX keeps its own spelling. */
export function demoLabel(venue: AccountVenue): string {
  return venue === 'OKX_DEMO' ? 'OKX demo' : `${exchangeName(exchangeIdOf(venue) ?? '')} Demo`;
}

/**
 * Whether the venue's exchange can hold a trailing stop, from its plugin's manifest. OKX's is
 * known before the plugin list loads; for any other exchange nothing is offered until the
 * manifest says so. Paper and replay accounts always can.
 */
export function supportsTrailingStop(venue: AccountVenue, plugins: ExchangePluginList | null): boolean {
  const id = exchangeIdOf(venue);
  if (id === null) return true;
  const connect = plugins?.installed.find((p) => p.id === id)?.connect;
  return connect ? connect.trailingStop : id === 'okx';
}

/**
 * Whether the venue's exchange can trail by a price spread, not only by a ratio, from its plugin's
 * manifest. Only a manifest that says it cannot (Binance's) takes the option away; paper, OKX
 * and Bybit keep it.
 */
export function supportsTrailingSpread(venue: AccountVenue, plugins: ExchangePluginList | null): boolean {
  const id = exchangeIdOf(venue);
  if (id === null) return true;
  return plugins?.installed.find((p) => p.id === id)?.connect?.trailingSpread !== false;
}

/**
 * What to tell the owner when the venue's exchange places a new position's stop only after the
 * fill, from its plugin's manifest: null for paper and for an exchange that holds the stop from
 * the first fill (OKX, Bybit). The web's own text, from the connect note (owner decision B): the
 * server sends no copy. Pinned in apps/web/test/binance-connect.test.tsx.
 */
export function stopAfterFillNote(venue: AccountVenue, plugins: ExchangePluginList | null): string | null {
  const id = exchangeIdOf(venue);
  if (id === null || plugins?.installed.find((p) => p.id === id)?.connect?.attachedProtection !== false) return null;
  const name = exchangeName(id);
  return `${name} cannot hold a stop on an order before it fills, so each position this agent opens is briefly unprotected until MochiPrep places its stop.`;
}

/** What follows an account's name in a picker. */
export const venueSuffix = (venue: AccountVenue): string => (venue === 'PAPER' ? '' : isLiveVenue(venue) ? ' (REAL MONEY)' : ` (${demoLabel(venue)})`);
