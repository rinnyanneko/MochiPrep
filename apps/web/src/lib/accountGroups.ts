import type { PaperAccount } from '@mochiprep/shared';
import { demoLabel, exchangeIdOf, exchangeName, isLiveVenue } from './venue';

export interface AccountGroup {
  key: string;
  title: string;
  accounts: PaperAccount[];
}

/** Venue is exchange plus environment, so Demo and real-money accounts never share a group. */
function venueTitle(account: PaperAccount): string {
  return isLiveVenue(account.venue) ? exchangeName(exchangeIdOf(account.venue) ?? '') : demoLabel(account.venue);
}

/** The uid a group is keyed by: the main account's, which a sub-account reports and a main account is. */
const groupUid = (account: PaperAccount): string => account.masterUid ?? account.exchangeUid ?? '';

/**
 * Groups accounts for the pickers and the exchange card. The owner's group name wins over the
 * master uid; otherwise a main account and the subs that report it share a group. Paper accounts
 * form one group. Groups keep first-appearance order; the main account leads its group.
 */
export function groupAccounts(accounts: PaperAccount[]): AccountGroup[] {
  const groups = new Map<string, AccountGroup & { uid: string }>();
  for (const account of accounts) {
    let key: string;
    let title: string;
    let uid = '';
    if (account.venue === 'PAPER') {
      key = 'paper';
      title = 'Paper';
    } else if (account.groupLabel) {
      key = `${account.venue}|label|${account.groupLabel}`;
      title = `${venueTitle(account)} · ${account.groupLabel}`;
    } else {
      uid = groupUid(account);
      key = `${account.venue}|uid|${uid}`;
      title = uid ? `${venueTitle(account)} · Main account ${uid}` : venueTitle(account);
    }
    const group = groups.get(key) ?? { key, title, accounts: [], uid };
    group.accounts.push(account);
    groups.set(key, group);
  }
  return [...groups.values()].map(({ uid, ...group }) => ({
    ...group,
    // Array.sort is stable, so the rest keep their input order.
    accounts: uid ? [...group.accounts].sort((a, b) => Number(b.exchangeUid === uid) - Number(a.exchangeUid === uid)) : group.accounts,
  }));
}
