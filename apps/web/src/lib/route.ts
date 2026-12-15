/** The pages, and the tabs inside those that have them; the first tab is the one a bare address opens. */
export const PAGE_TABS = {
  dashboard: [],
  trading: [],
  ai: ['agents', 'decisions', 'arena'],
  history: [],
  settings: ['general', 'ai', 'exchanges', 'notifications', 'security'],
} as const satisfies Record<string, readonly string[]>;
export type Page = keyof typeof PAGE_TABS;
export type AiTab = (typeof PAGE_TABS)['ai'][number];
export type SettingsTab = (typeof PAGE_TABS)['settings'][number];
export interface Route {
  page: Page;
  tab: string | null;
}

/** Addresses from before the pages were merged; a bookmark or the launcher may still hold one. */
const MOVED: Record<string, string> = { paper: 'trading', markets: 'trading', agents: 'ai/agents', arena: 'ai/arena' };

/** What `#page/tab` opens. An unknown page opens the Dashboard, an unknown tab the page's first. */
export function parseRoute(hash: string): Route {
  const raw = hash.replace(/^#/, '');
  const [name = '', tab = ''] = (Object.hasOwn(MOVED, raw) ? MOVED[raw]! : raw).split('/');
  if (!Object.hasOwn(PAGE_TABS, name)) return { page: 'dashboard', tab: null };
  const page = name as Page;
  const tabs: readonly string[] = PAGE_TABS[page];
  return { page, tab: tabs.includes(tab) ? tab : (tabs[0] ?? null) };
}
