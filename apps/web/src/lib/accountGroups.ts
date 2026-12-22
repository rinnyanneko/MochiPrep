import type { PaperAccount } from '@mochiprep/shared';
import { t } from './i18n';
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

type Rank = [paperOrExchange: number, exchangeId: string, live: number];

/** Paper first, then OKX, then the other exchanges by id (as `exchangeNames` orders them); Demo before real money. */
function groupRank(account: PaperAccount): Rank {
  const id = exchangeIdOf(account.venue);
  let order = 2;
  if (id === null) order = 0;
  else if (id === 'okx') order = 1;
  return [order, id ?? '', isLiveVenue(account.venue) ? 1 : 0];
}

/** A main account leads the members that report its uid; accounts with no such tie keep their input order. */
function mainFirst(accounts: PaperAccount[]): PaperAccount[] {
  const reported = new Set(accounts.flatMap((a) => (a.masterUid ? [a.masterUid] : [])));
  const leads = (a: PaperAccount) => Number(!!a.exchangeUid && reported.has(a.exchangeUid));
  // Array.sort is stable, so the rest keep their input order.
  return [...accounts].sort((a, b) => leads(b) - leads(a));
}

/**
 * Groups accounts for the pickers and the exchange card, as the spec shows them: exchange, then
 * main account, then sub-account. The owner's group name wins over the master uid; otherwise a
 * main account and the subs that report it share a group. Paper accounts form one group. Groups
 * are ordered by exchange, then environment, and keep first-appearance order within those; the
 * main account leads its group.
 */
export function groupAccounts(accounts: PaperAccount[]): AccountGroup[] {
  const groups = new Map<string, AccountGroup & { uid: string; rank: Rank }>();
  for (const account of accounts) {
    let key: string;
    let title: string;
    let uid = '';
    if (account.venue === 'PAPER') {
      key = 'paper';
      title = t('Paper');
    } else if (account.groupLabel) {
      key = `${account.venue}|label|${account.groupLabel}`;
      title = `${venueTitle(account)} · ${account.groupLabel}`;
    } else {
      uid = groupUid(account);
      key = `${account.venue}|uid|${uid}`;
      title = venueTitle(account);
    }
    const group = groups.get(key) ?? { key, title, accounts: [], uid, rank: groupRank(account) };
    group.accounts.push(account);
    groups.set(key, group);
  }
  return [...groups.values()]
    .sort((a, b) => a.rank[0] - b.rank[0] || a.rank[1].localeCompare(b.rank[1]) || a.rank[2] - b.rank[2])
    .map(({ uid, rank: _rank, ...group }) => {
      // "Main account" is only said when a member reports it; a Binance sub never does, so its lone uid is just a UID.
      const reported = group.accounts.some((a) => a.masterUid === uid);
      const kind = reported ? t('Main account') : 'UID';
      const title = uid ? `${group.title} · ${kind} ${uid}` : group.title;
      return { ...group, title, accounts: mainFirst(group.accounts) };
    });
}
