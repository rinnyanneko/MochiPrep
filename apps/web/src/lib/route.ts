/** The pages, and the tabs inside those that have them. */
export const PAGE_TABS = {
  dashboard: [],
  trading: ['positions', 'orders', 'news'],
  ai: ['agents', 'decisions', 'arena'],
  history: ['closed', 'orders', 'fills', 'ledger'],
  settings: ['general', 'ai', 'exchanges', 'notifications', 'integrations', 'security'],
} as const satisfies Record<string, readonly string[]>;
export type Page = keyof typeof PAGE_TABS;
export interface Route {
  page: Page;
  /** Null when the address names none; the page then opens its usual one. */
  tab: string | null;
}

/** Addresses from before the pages were merged; a bookmark or the launcher may still hold one. */
const MOVED: Record<string, string> = { paper: 'trading', markets: 'trading', agents: 'ai/agents', arena: 'ai/arena' };

/** What `#page/tab` opens. An unknown page opens the Dashboard, and an unknown tab counts as none. */
export function parseRoute(hash: string): Route {
  const raw = hash.replace(/^#/, '');
  const [name = '', tab = ''] = (Object.hasOwn(MOVED, raw) ? MOVED[raw]! : raw).split('/');
  if (!Object.hasOwn(PAGE_TABS, name)) return { page: 'dashboard', tab: null };
  const page = name as Page;
  const tabs: readonly string[] = PAGE_TABS[page];
  return { page, tab: tabs.includes(tab) ? tab : null };
}
