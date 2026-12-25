import type { Agent, AutoPairsSettings, DataSource, DecisionRecord, PairScan, SymbolId } from '@mochiprep/shared';
import type { PairList } from '@/store';
import { t } from './i18n';
import { exchangeName, marketOf, type MarketAccount } from './venue';

/** What stands for the pairs of an agent that chooses its own. It reads the same in every language. */
export const AUTO = 'AUTO';

export const SCAN_HOURS: readonly AutoPairsSettings['scanHours'][] = [1, 4, 12, 24];

/** What AUTO starts with when it is turned on. */
export const NEW_AUTO: AutoPairsSettings = { maxPairs: 5, scanHours: 4, exclude: [] };

/** What the form edits: the agent's own settings, without where its scans stand. */
export function autoSettings(agent: Agent | null): AutoPairsSettings {
  if (!agent?.autoPairs) return NEW_AUTO;
  const { maxPairs, scanHours, exclude } = agent.autoPairs;
  return { maxPairs, scanHours, exclude };
}

/** What stands for an agent's pairs on its card and in the Arena, and the tooltip behind it. */
export function pairsLabel({ autoPairs, symbols }: Pick<Agent, 'autoPairs' | 'symbols'>): { text: string; title: string } {
  const pairs = symbols.join(', ');
  return autoPairs ? { text: AUTO, title: pairs || t('No pairs now') } : { text: pairs, title: pairs };
}

/** One line of an agent's list: a decision, or a scan that chose its pairs. */
export type AgentEntry = { decision: DecisionRecord } | { scan: PairScan };

const record = (entry: AgentEntry) => ('scan' in entry ? entry.scan : entry.decision);
export const entryId = (entry: AgentEntry): string => record(entry).id;

/**
 * Both newest first. The decisions were asked for with `limit`, so when they reach it, scans older
 * than the oldest of them are left out: the list would look as if the agent had decided nothing since.
 * The newest scan always stays, since it says why the agent has these pairs. Many pairs on a short
 * schedule reach the limit within hours, long before the next scan.
 */
export function agentEntries(decisions: DecisionRecord[], scans: PairScan[], limit: number): AgentEntry[] {
  const from = decisions.length >= limit ? decisions.at(-1)!.ts : -Infinity;
  const all: AgentEntry[] = [...decisions.map((decision) => ({ decision })), ...scans.filter((scan, n) => n === 0 || scan.ts >= from).map((scan) => ({ scan }))];
  // The sort is stable, so of two in the same millisecond the decision stays first: it came after.
  return all.sort((a, b) => record(b).ts - record(a).ts);
}

/** The pair a person means by ada, ADA, ADAUSDT or ADA-USDT-SWAP. */
export function pairSymbol(text: string): SymbolId {
  const base = text.trim().toUpperCase().replace(/-USDT(-SWAP)?$/, '').replace(/USDT$/, '');
  return `${base}USDT`;
}

/**
 * Why an agent on this account cannot choose its own pairs, and whether the owner can fix that in
 * Settings. Null when it can, or when the lists have not loaded: the core checks on save.
 */
export function noAuto(account: MarketAccount, source: DataSource, lists: PairList[] | null): { text: string; fixable: boolean } | null {
  if (account.venue !== 'PAPER') return { text: t('AUTO works only on live paper accounts for now.'), fixable: false };
  if (source === 'REPLAY') return { text: t('AUTO does not work in the replay, which holds only the pairs you chose.'), fixable: false };
  if (!lists) return null;
  const exchange = marketOf(account);
  const name = exchangeName(exchange);
  const list = lists.find((l) => l.exchange === exchange);
  // An exchange without its plugin has no list.
  switch (list ? list.noAutoPairs : 'PLUGIN') {
    case undefined:
      return null;
    case 'OFFLINE':
      return { text: t('AUTO needs live market data, which is turned off.'), fixable: false };
    case 'OLD_PLUGIN':
      return { text: t('Update the {name} plugin in Settings > Exchanges to use AUTO.', { name }), fixable: true };
    default:
      return { text: t('Needs the {name} plugin. Install it in Settings > Exchanges.', { name }), fixable: true };
  }
}
