import type { AccountVenue } from '@mochiprep/shared';

type Measured = { venue: AccountVenue; initialBalance: string; balance: { equity: string } };

/**
 * The accounts' return in percent against their starting capital, or NaN (shown as "–") when
 * there is none to measure against. Only paper accounts have starting capital. An exchange
 * account's `initialBalance` is its equity when it was first connected, and deposits and
 * withdrawals move equity after that: an account connected while empty recorded 6.2e-10 USDT and
 * showed a return of trillions of percent once funded. The Arena gives exchange accounts no
 * return for the same reason.
 */
export function returnPct(accounts: readonly Measured[]): number {
  if (accounts.some((a) => a.venue !== 'PAPER')) return Number.NaN;
  const initial = accounts.reduce((total, a) => total + Number(a.initialBalance), 0);
  if (!(initial > 0)) return Number.NaN;
  const equity = accounts.reduce((total, a) => total + Number(a.balance.equity), 0);
  return ((equity - initial) / initial) * 100;
}
