import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { create } from 'zustand';
import { DEFAULT_SYMBOLS, INSTRUMENTS, isDefaultSymbol, registerInstrument } from '@mochiprep/shared';
import type {
  AssetKind,
  AccountBalance,
  Agent,
  ArenaRow,
  DataSource,
  DecisionRecord,
  ExchangeStatus,
  FeedStatus,
  HealthStatus,
  InstrumentSpecification,
  PendingInstrument,
  PaperAccount,
  ProviderView,
  Quote,
  ReplayState,
  ServerEvent,
  SymbolId,
  Topic,
  VaultStatus,
} from '@mochiprep/shared';
import { api, forgetToken, getToken } from './lib/api';
import { formatDateTime, parseTimeZone, type TimeZonePref } from './lib/display';
import { UNKNOWN_TICK } from './lib/format';
import { assetKindOf } from './lib/assets';
import { activate, detectLocale, loadCatalog, type Locale } from './lib/i18n';
import { notificationWording } from './lib/notification-wording';
import { activateTerms, DEFAULT_TERMS, parseTerms, type Terms } from './lib/terms';
import { oneOf, useRemembered } from './lib/remembered';
import { PAGE_TABS, parseRoute, type Page } from './lib/route';
import { marketOf, type MarketAccount } from './lib/venue';

import { applyDirectionColors, parseDirectionColors, type DirectionColors } from './lib/direction-colors';

export type AccountView = PaperAccount & { balance: AccountBalance };
export interface Toast {
  id: number;
  level: 'info' | 'warn' | 'error';
  message: string;
}

interface State {
  connected: boolean;
  /** The running backend's version; null until it has answered. */
  version: string | null;
  /** Master password state. LOCKED means saved keys are sealed until the user unlocks. */
  vault: VaultStatus;
  replay: ReplayState | null;
  feeds: Partial<Record<DataSource, FeedStatus>>;
  quotes: Record<DataSource, Partial<Record<SymbolId, Quote>>>;
  /** Live quotes of the exchanges other than OKX, by lowercase exchange id. They never mix with `quotes`. */
  /** Other exchanges' quotes, by data source and exchange: a replayed Bybit price is never a live one. */
  exchangeQuotes: Record<DataSource, Record<string, Partial<Record<SymbolId, Quote>>>>;
  accounts: AccountView[];
  agents: Agent[];
  providers: ProviderView[];
  decisions: DecisionRecord[];
  decisionId: string | null;
  arena: ArenaRow[];
  exchange: ExchangeStatus[];
  /** Suggestions waiting for the user. */
  signals: DecisionRecord[];
  /** Every pair in the list. The replay has only the ones chosen for it. */
  symbols: SymbolId[];
  versions: Record<Topic, number>;
  page: Page;
  /** The open tab of a page that keeps its tab in the address. */
  tab: string | null;
  source: DataSource;
  accountId: string | null;
  theme: 'dark' | 'light';
  timeZone: TimeZonePref;
  directionColors: DirectionColors;
  /** The language in use. `App` reads it and `terms`, so a change re-renders every text. */
  locale: Locale;
  terms: Terms;
  toasts: Toast[];
  lastFillAt: number;
  lastAlertAt: number;

  setPage(page: Page, tab?: string, decisionId?: string): void;
  setSource(source: DataSource): void;
  setAccountId(id: string | null): void;
  toggleTheme(): void;
  setTimeZone(zone: TimeZonePref): void;
  setDirectionColors(colors: DirectionColors): void;
  setLocale(locale: Locale): Promise<void>;
  setTerms(terms: Terms): void;
  toast(level: Toast['level'], message: string): void;
  dismissToast(id: number): void;
  refreshState(): Promise<void>;
  refreshVersion(): Promise<void>;
  refresh(topics: Topic[]): Promise<void>;
  connect(): void;
}

const recall = (key: string) => {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
};
const remembered = (key: string, fallback: string) => recall(key) ?? fallback;
const remember = (key: string, value: string) => {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* Preferences are a convenience; private windows may refuse them. */
  }
};

/** Formats a timestamp in the chosen zone, and re-renders the caller when the choice changes. Every time shown goes through it. */
export function useDateTime() {
  const zone = useApp((s) => s.timeZone);
  return useCallback((ts: number | null | undefined) => formatDateTime(ts, zone), [zone]);
}

let toastId = 0;
const ALL_TOPICS: Topic[] = ['accounts', 'orders', 'positions', 'agents', 'decisions', 'providers', 'arena', 'exchange', 'instruments', 'vault', 'templates', 'integrations'];

export const useApp = create<State>((set, get) => ({
  connected: false,
  version: null,
  vault: 'OFF',
  replay: null,
  feeds: {},
  quotes: { REPLAY: {}, LIVE: {} },
  exchangeQuotes: { LIVE: {}, REPLAY: {} },
  accounts: [],
  agents: [],
  providers: [],
  decisions: [],
  decisionId: null,
  arena: [],
  exchange: [],
  signals: [],
  symbols: [...DEFAULT_SYMBOLS],
  versions: { accounts: 0, orders: 0, positions: 0, agents: 0, decisions: 0, providers: 0, arena: 0, exchange: 0, instruments: 0, news: 0, vault: 0, templates: 0, integrations: 0 },
  ...parseRoute(location.hash),
  source: remembered('mochi.source', 'REPLAY') as DataSource,
  accountId: null,
  theme: remembered('mochi.theme', 'dark') as 'dark' | 'light',
  timeZone: parseTimeZone(recall('mochi.timeZone')),
  directionColors: parseDirectionColors(recall('mochi.directionColors'), recall('mochi.flipColors')),
  locale: 'en',
  terms: DEFAULT_TERMS,
  toasts: [],
  lastFillAt: 0,
  lastAlertAt: 0,

  setPage(page, tab, decisionId) {
    const hash = tab ? `${page}/${tab}` : page;
    // The decision first: the address change below shows the page at once in some browsers.
    set({ ...parseRoute(hash), decisionId: decisionId ?? null });
    location.hash = hash;
  },
  setSource(source) {
    remember('mochi.source', source);
    set({ source, accountId: null });
    void api.get<Quote[]>(`/market/quotes?source=${source}`).then((quotes) => {
      for (const quote of quotes) applyQuote(quote);
    });
  },
  setAccountId(accountId) {
    set({ accountId });
  },
  toggleTheme() {
    const theme = get().theme === 'dark' ? 'light' : 'dark';
    remember('mochi.theme', theme);
    document.documentElement.dataset.theme = theme;
    applyDirectionColors(get().directionColors, theme);
    set({ theme });
  },
  setTimeZone(timeZone) {
    remember('mochi.timeZone', timeZone);
    set({ timeZone });
  },
  setDirectionColors(colors) {
    const directionColors = parseDirectionColors(JSON.stringify(colors), null);
    remember('mochi.directionColors', JSON.stringify(directionColors));
    applyDirectionColors(directionColors, get().theme);
    set({ directionColors });
    wordingChosen();
  },
  async setLocale(locale) {
    if (!(await showLocale(locale))) return;
    languageShown = true;
    remember('mochi.locale', locale);
    wordingChosen();
  },
  setTerms(terms) {
    // Through the parser, so what is shown now is exactly what a reload would show.
    const checked = parseTerms(JSON.stringify(terms));
    remember('mochi.terms', JSON.stringify(checked));
    activateTerms(checked);
    set({ terms: checked });
    wordingChosen();
  },
  toast(level, message) {
    const id = ++toastId;
    set((s) => ({ toasts: [...s.toasts.slice(-3), { id, level, message }] }));
    setTimeout(() => get().dismissToast(id), level === 'error' ? 9000 : 5000);
  },
  dismissToast(id) {
    set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) }));
  },
  async refreshState() {
    const state = await api.get<{ vault: VaultStatus; replay: ReplayState; feeds: FeedStatus[] }>('/state');
    set({
      vault: state.vault,
      replay: state.replay,
      feeds: Object.fromEntries(state.feeds.map((f) => [f.source, f])),
    });
  },
  async refreshVersion() {
    // Unknown beats stale: after a failed read, the old version may be the replaced backend's.
    const version = await api.get<HealthStatus>('/health').then((health) => health.version, () => null);
    set({ version });
  },
  async refresh(topics) {
    const jobs: Promise<void>[] = [];
    if (topics.includes('accounts')) jobs.push(api.get<AccountView[]>('/accounts').then((accounts) => set({ accounts })));
    if (topics.includes('agents')) jobs.push(api.get<Agent[]>('/agents').then((agents) => set({ agents })));
    if (topics.includes('providers')) jobs.push(api.get<ProviderView[]>('/providers').then((providers) => set({ providers })));
    if (topics.includes('decisions')) {
      jobs.push(api.get<DecisionRecord[]>('/signals').then((signals) => set({ signals })));
      jobs.push(
        api.get<DecisionRecord[]>('/decisions?limit=200').then((decisions) => {
          const previous = get().decisions[0];
          const newest = decisions[0];
          if (newest && newest.id !== previous?.id) {
            if (newest.outcome === 'EXECUTED') set({ lastFillAt: Date.now() });
            if (newest.outcome === 'RISK_REJECTED') set({ lastAlertAt: Date.now() });
          }
          set({ decisions });
        }),
      );
    }
    if (topics.includes('instruments')) {
      jobs.push(
        api.get<InstrumentSpecification[]>('/instruments').then((specs) => {
          for (const spec of specs) registerInstrument(spec);
          set({ symbols: specs.map((s) => s.symbol) });
        }),
      );
    }
    if (topics.includes('vault')) jobs.push(api.get<{ status: VaultStatus }>('/vault').then(({ status }) => set({ vault: status })));
    if (topics.includes('exchange')) jobs.push(api.get<ExchangeStatus[]>('/exchange/status').then((exchange) => set({ exchange })));
    if (topics.includes('arena')) jobs.push(api.get<ArenaRow[]>('/arena').then((arena) => set({ arena })));
    await Promise.allSettled(jobs);
    set((s) => {
      const versions = { ...s.versions };
      for (const topic of topics) versions[topic]++;
      return { versions };
    });
  },
  connect() {
    void boot();
  },
}));

let wordingSent: Promise<unknown> = Promise.resolve();
/** The remembered language is on screen. Before that the words are still English ones. */
let languageShown = false;
/** A choice the backend has not stored yet. */
let wordingOwed = false;

/**
 * Gives the backend the words and colours for Discord and Telegram messages, one at a time so the
 * last choice is the one kept. Without a choice to store it only fills in for a backend that has
 * none: merely opening a page in another language changes nothing.
 */
function sendWording() {
  if (!languageShown) return;
  wordingSent = wordingSent.then(async () => {
    const onlyIfUnset = !wordingOwed;
    wordingOwed = false;
    try {
      await api.put('/settings/notifications/wording', { wording: notificationWording(useApp.getState().directionColors), onlyIfUnset });
    } catch {
      // Kept for the next connect. Only the look of messages waits for it, so nothing is shown.
      if (!onlyIfUnset) wordingOwed = true;
    }
  });
}

function wordingChosen() {
  wordingOwed = true;
  sendWording();
}

let localeRequest = 0;

/** Loads and shows a language. False when a later choice overtook this one; throws when it cannot load. */
async function showLocale(locale: Locale): Promise<boolean> {
  const mine = ++localeRequest;
  const catalog = await loadCatalog(locale);
  if (mine !== localeRequest) return false;
  activate(locale, catalog);
  document.documentElement.lang = locale;
  useApp.setState({ locale });
  return true;
}

/**
 * The remembered language and terms, before the first render so no text flashes in another language.
 * A first visit follows the browser and stores nothing, so it keeps following until a choice is made.
 */
/**
 * The open tab of a page: the one in the address, else the one last open there. Picking one puts it
 * in the address, so back, reload and a link find it.
 */
export function usePageTab(page: 'trading' | 'history', usual: string): [string, (tab: string) => void] {
  const inAddress = useApp((s) => (s.page === page ? s.tab : null));
  const [last, setLast] = useRemembered<string>(`${page}.tab`, usual, oneOf<string>(PAGE_TABS[page]));
  return [
    inAddress ?? last,
    (tab) => {
      setLast(tab);
      useApp.getState().setPage(page, tab);
    },
  ];
}

export async function restoreLanguage() {
  const terms = parseTerms(recall('mochi.terms'));
  activateTerms(terms);
  useApp.setState({ terms });
  // English needs no download, so a catalog that cannot load leaves a working interface.
  // False too when a choice made meanwhile overtook it, which then shows and sends its own.
  const shown = await showLocale(detectLocale(recall('mochi.locale'), navigator.languages)).catch(() => false);
  if (shown) languageShown = true;
  sendWording();
}

function applyQuote(quote: Quote) {
  useApp.setState((s) => ({
    quotes: { ...s.quotes, [quote.source]: { ...s.quotes[quote.source], [quote.symbol]: quote } },
  }));
}

/**
 * How many streamed quotes each source's exchange pair has had. A snapshot read while one
 * arrived is older than it, and a replay can move backward, so times cannot tell which is newer.
 */
const quoteRevisions = new Map<string, number>();
const revisionKey = (source: DataSource, exchange: string, symbol: SymbolId) => `${source}/${exchange}/${symbol}`;
const quoteRevision = (key: string) => quoteRevisions.get(key) ?? 0;

function applyExchangeQuote(exchange: string, quote: Quote) {
  useApp.setState((s) => {
    const source = s.exchangeQuotes[quote.source];
    const own = { ...source[exchange], [quote.symbol]: quote };
    return { exchangeQuotes: { ...s.exchangeQuotes, [quote.source]: { ...source, [exchange]: own } } };
  });
}

/** A streamed quote of another exchange than OKX: always the newest. */
export function streamExchangeQuote(exchange: string, quote: Quote) {
  const key = revisionKey(quote.source, exchange, quote.symbol);
  quoteRevisions.set(key, quoteRevision(key) + 1);
  applyExchangeQuote(exchange, quote);
}

/** Notes what the stream had delivered as a snapshot of the exchange's quotes is asked for, then applies the snapshot's answer. */
export function quoteSnapshot(source: DataSource, exchange: string): (quotes: Quote[]) => void {
  const asked = new Map([...quoteRevisions].filter(([key]) => key.startsWith(`${source}/${exchange}/`)));
  return (quotes) => {
    for (const quote of quotes) {
      // A pair streamed since the snapshot was asked for keeps its newer quote.
      const key = revisionKey(source, exchange, quote.symbol);
      if (quoteRevision(key) === (asked.get(key) ?? 0)) applyExchangeQuote(exchange, quote);
    }
  };
}

function onEvent(event: ServerEvent) {
  const app = useApp.getState();
  switch (event.type) {
    case 'heartbeat':
      break;
    case 'quote':
      if (event.exchange && event.exchange !== 'okx') streamExchangeQuote(event.exchange, event.quote);
      else applyQuote(event.quote);
      break;
    case 'feed':
      useApp.setState((s) => ({ feeds: { ...s.feeds, [event.status.source]: event.status } }));
      break;
    case 'replay':
      useApp.setState({ replay: event.state });
      break;
    case 'invalidate':
      void app.refresh(event.topics);
      break;
    case 'toast':
      app.toast(event.level, event.message);
      if (event.level === 'error') useApp.setState({ lastAlertAt: Date.now() });
      break;
  }
}

let source: EventSource | null = null;
let intentionallyDisconnected = false;

export function disconnectBackend() {
  intentionallyDisconnected = true;
  source?.close();
  source = null;
  forgetToken();
  useApp.setState({ connected: false });
}
let lastEventAt = Date.now();
const STREAM_SILENCE_MS = 40_000;

async function openStream() {
  if (intentionallyDisconnected) return;
  source?.close();
  try {
    const token = await getToken();
    if (intentionallyDisconnected) return;
    source = new EventSource(`/api/events?token=${token}`);
  } catch {
    reconnectStream();
    return;
  }
  source.onopen = () => {
    lastEventAt = Date.now();
    useApp.setState({ connected: true });
    const app = useApp.getState();
    void app.refreshState();
    // On every connect: an update restarts the backend under a page that stays open.
    void app.refreshVersion();
    void app.refresh(ALL_TOPICS);
    sendWording();
  };
  source.onmessage = (message) => {
    lastEventAt = Date.now();
    onEvent(JSON.parse(message.data) as ServerEvent);
  };
  source.onerror = reconnectStream;
}

function reconnectStream() {
  if (intentionallyDisconnected) return;
  useApp.setState({ connected: false });
  source?.close();
  forgetToken();
  setTimeout(() => void openStream(), 2000);
}

async function boot() {
  document.documentElement.dataset.theme = useApp.getState().theme;
  applyDirectionColors(useApp.getState().directionColors, useApp.getState().theme);
  useApp.getState().setSource(useApp.getState().source);
  await openStream();
  // A proxy can keep a dead stream looking open, so silence counts as a disconnect.
  setInterval(() => {
    if (Date.now() - lastEventAt > STREAM_SILENCE_MS) {
      lastEventAt = Date.now();
      reconnectStream();
    }
  }, 5000);
  // Live marks move without engine events, so open PnL is re-read on a timer.
  setInterval(() => {
    if (!intentionallyDisconnected && useApp.getState().source === 'LIVE' && !document.hidden) {
      void useApp.getState().refresh(['accounts', 'positions']);
    }
  }, 3000);
}

/** Fetches on mount and whenever one of the topics is invalidated by the backend. */
export function useQuery<T>(fetcher: () => Promise<T>, deps: unknown[], topics: Topic[] = []) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const versions = useApp((s) => topics.reduce((sum, t) => sum + s.versions[t], 0));
  const sequence = useRef(0);
  const latest = useRef(fetcher);
  latest.current = fetcher;

  const load = useCallback(() => {
    const mine = ++sequence.current;
    latest
      .current()
      .then((value) => {
        if (mine === sequence.current) {
          setData(value);
          setError(null);
        }
      })
      .catch((e: Error) => {
        if (mine === sequence.current) setError(e.message);
      });
  }, []);

  // eslint-disable-next-line react-hooks/exhaustive-deps
  useEffect(load, [...deps, versions]);
  /** Shows what an action answered, until the next load. */
  const update = useCallback((change: (data: T) => T) => setData((now) => now && change(now)), []);
  return { data, error, reload: load, update };
}

/** Runs an action, turns failure into a toast, and reports whether it succeeded. */
export async function attempt<T>(action: () => T | Promise<T>): Promise<T | undefined> {
  try {
    return await action();
  } catch (error) {
    useApp.getState().toast('error', (error as Error).message);
    return undefined;
  }
}

/** The replay plays recorded OKX bars; false while it plays the bundled synthetic tape (offline). */
export const useRecordedReplay = (): boolean => useApp((s) => s.feeds.REPLAY?.provider === 'OKX history replay');

/** BTC, or the first of `symbols` when the owner removed it. */
export const firstPair = (symbols: SymbolId[]): SymbolId => (symbols.includes('BTCUSDT') ? 'BTCUSDT' : (symbols[0] ?? 'BTCUSDT'));

/** Pairs that exist on the data source in view. */
export const useSymbols = (): SymbolId[] => {
  const symbols = useApp((s) => s.symbols);
  const source = useApp((s) => s.source);
  const replayed = useApp((s) => s.replay?.pairs);
  return useMemo(() => {
    if (source !== 'REPLAY') return symbols;
    const okx = replayed?.filter((p) => p.exchange === 'okx').map((p) => p.symbol);
    return symbols.filter(okx ? (symbol) => okx.includes(symbol) : isDefaultSymbol);
  }, [source, symbols, replayed]);
};

/** The loaded replay's pairs on `exchange`, in its order; null without one, or off the replay. */
export const useReplayedSymbols = (exchange: string | undefined): SymbolId[] | null => {
  const source = useApp((s) => s.source);
  const replayed = useApp((s) => s.replay?.pairs);
  return useMemo(() => {
    if (source !== 'REPLAY' || !exchange || !replayed) return null;
    return replayed.filter((p) => p.exchange === exchange).map((p) => p.symbol);
  }, [source, exchange, replayed]);
};

/** The other exchanges the loaded replay plays, in its order. */
export const useReplayedExchanges = (): string[] => {
  const replayed = useApp((s) => s.replay?.pairs);
  return useMemo(() => [...new Set((replayed ?? []).map((p) => p.exchange).filter((e) => e !== 'okx'))], [replayed]);
};

/**
 * The quote of a pair: from `exchange`'s own feed when it is not OKX, otherwise from the data
 * source in view. The first read of an exchange also fetches its current quotes, since the
 * stream only sends changes.
 */
export const useQuote = (source: DataSource, symbol: SymbolId, exchange?: string): Quote | undefined => {
  const own = useApp((s) => (exchange ? s.exchangeQuotes[source][exchange]?.[symbol] : undefined));
  const shared = useApp((s) => s.quotes[source][symbol]);
  useEffect(() => {
    if (!exchange) return;
    const apply = quoteSnapshot(source, exchange);
    void api
      .get<Quote[]>(`/market/quotes?source=${source}&exchange=${exchange}`)
      .then(apply)
      .catch(() => undefined);
  }, [source, exchange]);
  return exchange ? own : shared;
};

/**
 * Another exchange's own contract specifications, by pair, for agents and tickets on its accounts.
 * Kept apart from the shared registry, which holds OKX's: the same pair has a different step,
 * minimum and tick on each exchange. `specs` is null until known; OKX and paper use `INSTRUMENTS`.
 * A failed load says why in `error`, and `reload` tries again.
 */
export const useExchangeInstruments = (
  exchange: string | undefined,
): { specs: Readonly<Record<SymbolId, InstrumentSpecification>> | null; error: string | null; reload(): void } => {
  const { data, error, reload } = useQuery(
    () => (exchange ? api.get<InstrumentSpecification[]>(`/instruments?exchange=${exchange}`).then((list) => ({ exchange, list })) : Promise.resolve(null)),
    [exchange],
    ['instruments', 'exchange'],
  );
  // Each result carries its exchange, as for the pending pairs below: `useQuery` keeps the last one.
  // An empty list is not "the exchange lists nothing": the registry is empty until the exchange's
  // plugin has listed its contracts (after a restart with the vault locked, say). Not known yet.
  const specs = useMemo(() => (data && data.exchange === exchange && data.list.length > 0 ? Object.fromEntries(data.list.map((spec) => [spec.symbol, spec])) : null), [data, exchange]);
  return { specs, error, reload };
};

/**
 * The pairs another exchange lists but has not reported leverage brackets for (Binance), by pair,
 * each with the server's text for why it cannot open a position. A held position on one still
 * exits. Empty for paper, OKX and any exchange without such pairs. A failed load says why in
 * `error`, and `reload` tries again.
 */
export const usePendingInstruments = (
  exchange: string | undefined,
): { pending: Readonly<Record<SymbolId, PendingInstrument>>; error: string | null; reload(): void } => {
  // `useQuery` keeps the last result while a new request runs and after a failed one, so each
  // result carries its exchange: another venue's pairs must never size this venue's exit ticket.
  const { data, error, reload } = useQuery(
    () =>
      exchange
        ? api.get<PendingInstrument[]>(`/instruments/pending?exchange=${exchange}`).then((pairs) => ({ exchange, pairs }))
        : Promise.resolve({ exchange, pairs: [] as PendingInstrument[] }),
    [exchange],
    ['instruments', 'exchange'],
  );
  const pending = useMemo(
    () => (data && data.exchange === exchange ? Object.fromEntries(data.pairs.map((pair) => [pair.symbol, pair])) : {}),
    [data, exchange],
  );
  return { pending, error: exchange ? error : null, reload };
};

/** The pairs another exchange lists. Null until known (or while its list is empty); OKX and paper use `useSymbols`. */
export const useExchangeSymbols = (exchange: string | undefined): SymbolId[] | null => {
  const { specs } = useExchangeInstruments(exchange);
  return useMemo(() => (specs ? Object.keys(specs) : null), [specs]);
};

/**
 * The price tick to show a pair at on an account: its own exchange's when that is not OKX, since a
 * pair can price far finer there; undefined for OKX and paper made on it, which then use `INSTRUMENTS` as
 * before. Until that exchange's specifications load, or if they cannot, `UNKNOWN_TICK`.
 */
export const usePriceTicks = (): ((accountId: string | undefined, symbol: SymbolId) => string | undefined) => {
  const accounts = useApp((s) => s.accounts);
  const key = [...new Set(accounts.map(marketExchangeOf).filter((e): e is string => !!e))].sort((a, b) => a.localeCompare(b)).join(',');
  const { data } = useQuery(
    () =>
      Promise.all(
        (key ? key.split(',') : []).map((exchange) =>
          api
            .get<InstrumentSpecification[]>(`/instruments?exchange=${exchange}`)
            .then((specs) => [exchange, Object.fromEntries(specs.map((spec) => [spec.symbol, spec.priceTick]))] as const)
            // Display only: without the exchange's ticks, its prices show as a dash, not at OKX's tick.
            .catch(() => [exchange, {}] as const),
        ),
      ).then((entries) => Object.fromEntries(entries) as Record<string, Record<SymbolId, string>>),
    [key],
    ['instruments', 'exchange'],
  );
  return useCallback((accountId: string | undefined, symbol: SymbolId) => accountPriceTick(accounts, data, accountId, symbol), [accounts, data]);
};

/** `usePriceTicks`' answer from the accounts and each non-OKX exchange's ticks by pair. */
export const accountPriceTick = (
  accounts: readonly Pick<AccountView, 'id' | 'venue' | 'marketExchange'>[],
  ticks: Readonly<Record<string, Readonly<Record<SymbolId, string>>>> | null,
  accountId: string | undefined,
  symbol: SymbolId,
): string | undefined => {
  const exchange = marketExchangeOf(accounts.find((a) => a.id === accountId));
  // Another exchange's tick, or UNKNOWN_TICK: never OKX's tick for a pair on a different exchange.
  return exchange ? (ticks?.[exchange]?.[symbol] ?? UNKNOWN_TICK) : undefined;
};

/** The lowercase exchange id whose own market data an account uses: undefined for OKX, and for paper made on it. */
export const marketExchangeOf = (account: MarketAccount | undefined): string | undefined => {
  const id = account && marketOf(account);
  return id && id !== 'okx' ? id : undefined;
};

/**
 * What each pair on `exchange` follows: OKX's registered specs, or that exchange's own. A pair
 * not known yet reads as crypto, as every pair did before stocks.
 */
export const useAssetKinds = (exchange: string | undefined): ((symbol: SymbolId) => AssetKind) => {
  const own = exchange && exchange !== 'okx' ? exchange : undefined;
  const { specs } = useExchangeInstruments(own);
  // OKX's specs are registered as the list loads, so they change with it.
  const symbols = useApp((s) => s.symbols);
  return useCallback((symbol: SymbolId) => assetKindOf(own ? specs?.[symbol] : INSTRUMENTS[symbol]), [own, specs, symbols]);
};

/** One exchange's own pair list. */
export interface PairList {
  exchange: string;
  name: string;
  symbols: SymbolId[];
  /** Those of them an agent added. They leave once nothing uses them. Absent when there are none. */
  agentAdded?: SymbolId[];
  /** Why no agent on this exchange can choose its own pairs now. Absent when one can. */
  noAutoPairs?: 'OFFLINE' | 'PLUGIN' | 'OLD_PLUGIN';
}

/** OKX's pair list and every other installed exchange's. Null until loaded. */
export const usePairLists = (): PairList[] | null => usePairListsQuery().data;

/** [`usePairLists`] with why it could not be read, and a retry. */
export const usePairListsQuery = () => useQuery(() => api.get<PairList[]>('/instruments/lists'), [], ['instruments', 'exchange']);

/** Pending suggestions on the data source in view. */
export const useSourceSignals = () => {
  const signals = useApp((s) => s.signals);
  const source = useApp((s) => s.source);
  return signals.filter((s) => s.source === source);
};

/** Accounts on the data source currently in view. */
export const useSourceAccounts = () => {
  const accounts = useApp((s) => s.accounts);
  const source = useApp((s) => s.source);
  return accounts.filter((a) => a.source === source);
};
