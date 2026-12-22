import {
  Bot,
  Database,
  CircleAlert,
  History,
  Info,
  LayoutDashboard,
  CandlestickChart,
  Moon,
  OctagonX,
  PanelLeftClose,
  PanelLeftOpen,
  Pause,
  Play,
  Settings,
  SkipForward,
  Sun,
  TriangleAlert,
  X,
} from 'lucide-react';
import { useEffect, useState, type ReactNode } from 'react';
import { api } from '@/lib/api';

import { DYOR_NOTICE } from '@/lib/notices';
import { ReplayDataDialog } from '@/components/ReplayData';
import type { ReplayDataView } from '@mochiprep/shared';
import { cn } from '@/lib/utils';
import { exchangeNames, isLiveVenue } from '@/lib/venue';
import { isBoolean, useRemembered } from '@/lib/remembered';
import type { Page } from '@/lib/route';
import { attempt, disconnectBackend, useApp, useDateTime, useSourceSignals } from '@/store';
import { Mochi, MOOD_LABEL, type MochiMood } from './Mochi';
import { Badge, Button, Dialog, Segmented, Select, type Tone } from './ui';
import { ShutdownButton, UpdateBanner } from './LauncherControls';
import { UnlockBanner } from './VaultCard';
import { msg, t, tn } from '@/lib/i18n';

const NAV: { id: Page; label: string; icon: typeof Bot }[] = [
  { id: 'dashboard', label: msg('Dashboard'), icon: LayoutDashboard },
  { id: 'trading', label: msg('Trading'), icon: CandlestickChart },
  { id: 'ai', label: 'AI', icon: Bot },
  { id: 'history', label: msg('History'), icon: History },
  { id: 'settings', label: msg('Settings'), icon: Settings },
];

/** Mascot state always reflects real app state, most urgent first. */
function useMood(): MochiMood {
  const agents = useApp((s) => s.agents);
  const lastFillAt = useApp((s) => s.lastFillAt);
  const lastAlertAt = useApp((s) => s.lastAlertAt);
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  if (agents.some((a) => a.status === 'ERROR' || a.statusDetail?.startsWith('Auto-paused'))) return 'confused';
  if (now - lastAlertAt < 5000) return 'alert';
  if (now - lastFillAt < 4000) return 'happy';
  if (agents.some((a) => a.running || a.status === 'ANALYZING')) return 'thinking';
  return 'sleeping';
}

/** `icon` shows only the sign, for the collapsed sidebar and the phone; the name stays for a screen reader. */
function StopAllButton({ className, icon }: Readonly<{ className?: string; icon?: boolean }>) {
  const agents = useApp((s) => s.agents);
  const armed = useApp((s) => s.exchange.some((e) => isLiveVenue(e.venue) && e.armed));
  const venues = useApp((s) => s.exchange);
  const [confirming, setConfirming] = useState(false);
  const active = agents.filter((a) => a.running).length;

  const stopAll = async () => {
    const result = await attempt(() => api.post<{ stopped: number }>('/agents/stop-all'));
    setConfirming(false);
    if (result) useApp.getState().toast('info', tn('Stopped {n} agent, disarmed real orders, paused the replay.', 'Stopped {n} agents, disarmed real orders, paused the replay.', result.stopped));
  };

  return (
    <>
      <Button
        variant="danger"
        size={icon ? 'icon' : 'md'}
        className={className}
        aria-label={icon ? t('Stop all agents') : undefined}
        title={icon ? t('Stop all agents') : undefined}
        onClick={() => setConfirming(true)}
        disabled={active === 0 && !armed}
      >
        <OctagonX /> {!icon && <>{t('Stop all agents')}{active > 0 ? ` (${active})` : ''}</>}
      </Button>
      <Dialog open={confirming} onOpenChange={setConfirming} title={t('Stop all agents?')} description={t('Every running agent stops, real orders are disarmed, and the replay pauses. Open positions, their stops and resting orders stay in place, on {venues} too.', { venues: exchangeNames(venues.map((e) => e.venue)) })}>
        <div className="flex justify-end gap-2">
          <Button onClick={() => setConfirming(false)}>{t('Keep running')}</Button>
          <Button variant="danger" onClick={stopAll}>
            <OctagonX /> {t('Stop all')}
          </Button>
        </div>
      </Dialog>
    </>
  );
}

/** The mark and mascot. Its mood ticks every second, so it re-renders alone, not the whole sidebar. */
function Brand({ collapsed }: Readonly<{ collapsed: boolean }>) {
  const mood = useMood();
  return (
    <div className={cn('items-center gap-2.5 px-4 pt-4 pb-3 max-lg:hidden lg:flex', collapsed && 'justify-center px-0')} title={collapsed ? t(MOOD_LABEL[mood]) : undefined}>
      <Mochi mood={mood} size={30} />
      <div className={cn('min-w-0', collapsed && 'sr-only')}>
        <div className="font-logo text-[15px] leading-none">
          Mochi<span className="text-brand">Prep</span>
        </div>
        <div className="mt-1 truncate text-[11px] text-ink-3" data-testid="mochi-mood">{t(MOOD_LABEL[mood])}</div>
      </div>
    </div>
  );
}

function Sidebar() {
  const page = useApp((s) => s.page);
  const setPage = useApp((s) => s.setPage);
  const pendingSignals = useSourceSignals().length;
  // Below lg the entries are a bar at the bottom, which never collapses.
  const [collapsed, setCollapsed] = useRemembered('sidebar.collapsed', false, isBoolean);

  return (
    <aside className={cn('flex shrink-0 flex-col border-line bg-surface max-lg:order-last max-lg:border-t lg:border-r', collapsed ? 'lg:w-14' : 'lg:w-52')}>
      <Brand collapsed={collapsed} />
      <nav className="flex gap-0.5 px-2 max-lg:py-1 lg:flex-1 lg:flex-col lg:py-2" aria-label={t('Main')}>
        {NAV.map((item) => (
          <button
            key={item.id}
            type="button"
            onClick={() => setPage(item.id)}
            aria-current={page === item.id ? 'page' : undefined}
            title={collapsed ? t(item.label) : undefined}
            className={cn(
              'flex items-center gap-2.5 rounded-md px-2.5 py-1.5 text-[13px] font-medium whitespace-nowrap transition-colors duration-100 max-lg:min-w-0 max-lg:flex-1 max-lg:flex-col max-lg:gap-0.5 max-lg:px-0 max-lg:text-[10px]',
              collapsed && 'relative lg:justify-center lg:px-0',
              page === item.id ? 'bg-surface-3 text-ink' : 'text-ink-2 hover:bg-surface-2 hover:text-ink',
            )}
          >
            <item.icon className="size-4 shrink-0" />
            <span className={cn('max-lg:max-w-full max-lg:truncate', collapsed && 'lg:sr-only')}>{t(item.label)}</span>
            {item.id === 'trading' && pendingSignals > 0 && (
              <span className={cn('num ml-auto rounded bg-accent px-1.5 text-[11px] text-accent-ink', collapsed && 'lg:absolute lg:top-0 lg:right-0')} data-testid="signal-count">{pendingSignals}</span>
            )}
          </button>
        ))}
      </nav>
      <div className={cn('flex flex-col gap-2 max-lg:hidden', collapsed ? 'items-center px-2 py-3' : 'p-3')}>
        <Button
          size={collapsed ? 'icon' : 'sm'}
          variant="ghost"
          className={collapsed ? undefined : 'justify-start'}
          aria-label={collapsed ? t('Expand the menu') : undefined}
          title={collapsed ? t('Expand the menu') : undefined}
          onClick={() => setCollapsed(!collapsed)}
        >
          {collapsed ? <PanelLeftOpen /> : <><PanelLeftClose /> {t('Collapse the menu')}</>}
        </Button>
        <StopAllButton icon={collapsed} className={collapsed ? undefined : 'w-full'} />
      </div>
    </aside>
  );
}

const FEED_TONE: Record<string, Tone> = {
  CONNECTED: 'up',
  OFFLINE_REPLAY: 'info',
  CONNECTING: 'warn',
  DEGRADED: 'warn',
  DISCONNECTED: 'down',
};
const FEED_LABEL: Record<string, string> = {
  CONNECTED: msg('OKX live'),
  CONNECTING: msg('Connecting'),
  DEGRADED: msg('OKX degraded'),
  DISCONNECTED: msg('OKX offline'),
};

/** The two names the backend gives the replay's data (`runtime/mod.rs`); any other shows as sent. */
export const REPLAY_PROVIDERS = [msg('OKX history replay'), msg('Synthetic replay')];

export function FeedBadge() {
  const source = useApp((s) => s.source);
  const feed = useApp((s) => s.feeds[source]);
  if (!feed) return null;
  // The replay names its own data: recorded OKX history, or the synthetic tape offline.
  const label = t(feed.state === 'OFFLINE_REPLAY' ? feed.provider : (FEED_LABEL[feed.state] ?? feed.state));
  return (
    <Badge tone={FEED_TONE[feed.state]} title={feed.detail} data-testid="feed-status">
      <span className="size-1.5 rounded-full bg-current" />
      {label}
    </Badge>
  );
}

/**
 * The first time the replay is shown, loads the dates picked last if every minute of them is
 * saved: that needs no download. Otherwise the owner picks dates first. Follows a download
 * while it runs.
 */
function useReplayData(replay: ReturnType<typeof useApp.getState>['replay']) {
  const missing = replay !== null && !replay.loaded && replay.downloading === undefined && replay.loadError === undefined;
  const downloading = replay?.downloading !== undefined;
  useEffect(() => {
    if (!missing) return;
    void (async () => {
      const view = await api.get<ReplayDataView>('/replay/data').catch(() => null);
      if (!view?.history || !view.chosenReady) return;
      await attempt(() => api.post('/replay/load', {}));
      await useApp.getState().refreshState();
    })();
  }, [missing]);
  // The backend announces when a download starts and ends; the share done in between is polled.
  useEffect(() => {
    if (!downloading) return;
    const timer = setInterval(() => void useApp.getState().refreshState(), 1000);
    return () => clearInterval(timer);
  }, [downloading]);
}

function ReplayControls() {
  const dateTime = useDateTime();
  const replay = useApp((s) => s.replay);
  const [choosing, setChoosing] = useState(false);
  useReplayData(replay);
  if (!replay) return null;
  const send = (body: object) => attempt(() => api.post('/replay', body));
  const dialog = choosing && <ReplayDataDialog onClose={() => setChoosing(false)} />;
  if (replay.downloading !== undefined) {
    return (
      <div className="min-w-0 text-xs" data-testid="replay-download">
        <div className="truncate text-[11px] text-ink-2">{t('Downloading OKX history {percent}%', { percent: Math.round(replay.downloading * 100) })}</div>
        <div className="mt-1 h-1 w-36 overflow-hidden rounded-full bg-surface-3">
          <div className="h-full rounded-full bg-accent" style={{ width: `${replay.downloading * 100}%` }} />
        </div>
      </div>
    );
  }
  if (!replay.loaded) {
    return (
      <div className="flex min-w-0 items-center gap-2 text-xs" data-testid="replay-controls">
        {replay.loadError && (
          <>
            <span className="max-w-64 truncate text-down" title={replay.loadError}>{replay.loadError}</span>
            <Button size="sm" onClick={() => attempt(() => api.post('/replay/load', {})).then(() => useApp.getState().refreshState())}>{t('Retry')}</Button>
          </>
        )}
        <Button size="sm" variant="primary" onClick={() => setChoosing(true)} data-testid="choose-replay-data"><Database /> {t('Choose replay dates')}</Button>
        {dialog}
      </div>
    );
  }
  return (
    <div className="flex min-w-0 items-center gap-2" data-testid="replay-controls">
      <Button size="icon" variant={replay.playing ? 'secondary' : 'primary'} aria-label={replay.playing ? t('Pause replay') : t('Play replay')} disabled={replay.atEnd} onClick={() => send({ playing: !replay.playing })}>
        {replay.playing ? <Pause /> : <Play />}
      </Button>
      <Button size="icon" variant="ghost" aria-label={t('Step 15 minutes')} title={t('Step 15 minutes')} disabled={replay.atEnd || replay.playing} onClick={() => send({ steps: 15 })}>
        <SkipForward />
      </Button>
      <Select aria-label={t('Replay speed')} className="h-8 w-32 text-xs max-sm:w-28" value={replay.speed} onChange={(e) => send({ speed: Number(e.target.value) })}>
        {[1, 5, 20, 60, 240].map((s) => (
          <option key={s} value={s}>{t('{n} min/s', { n: s })}</option>
        ))}
      </Select>
      <Button size="icon" variant="ghost" aria-label={t('Replay data')} title={t('Replay dates and saved data')} onClick={() => setChoosing(true)}>
        <Database />
      </Button>
      <div className="min-w-0 max-sm:hidden">
        <div className="num truncate text-[11px] text-ink-2" data-testid="replay-time">{dateTime(replay.now)}</div>
        <div className="mt-1 h-1 w-36 overflow-hidden rounded-full bg-surface-3">
          <div className="h-full rounded-full bg-accent" style={{ width: `${replay.progress * 100}%` }} />
        </div>
      </div>
      {dialog}
    </div>
  );
}

function TopBar({ onStopped }: Readonly<{ onStopped: () => void }>) {
  const source = useApp((s) => s.source);
  const setSource = useApp((s) => s.setSource);
  const theme = useApp((s) => s.theme);
  const toggleTheme = useApp((s) => s.toggleTheme);
  const connected = useApp((s) => s.connected);
  const armedReal = useApp((s) => s.exchange.filter((e) => isLiveVenue(e.venue) && e.armed).length);
  const anyExchange = useApp((s) => s.exchange.some((e) => e.connected));
  return (
    <header className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-line bg-surface px-4 py-2 max-sm:gap-x-2">
      <Segmented
        label={t('Market data source')}
        value={source}
        onChange={setSource}
        options={[
          { value: 'REPLAY', label: t('Replay') },
          { value: 'LIVE', label: t('Live OKX') },
        ]}
      />
      {/* On a phone the buttons share the first row with the source, and the feed goes below. */}
      <div className="flex min-w-0 items-center gap-x-3 gap-y-2 max-sm:order-last max-sm:w-full max-sm:flex-wrap max-sm:gap-x-1.5">
        <FeedBadge />
        {source === 'REPLAY' && <ReplayControls />}
      </div>
      <div className="ml-auto flex items-center gap-2 max-sm:gap-1">
        <StopAllButton icon className="lg:hidden" />
        {armedReal > 0 ? (
          <Badge tone="down" data-testid="real-money-badge"><TriangleAlert /> {t('Real money armed')}</Badge>
        ) : (
          <span className="text-xs text-ink-3 max-sm:hidden">{anyExchange ? t('Real orders off') : t('Paper only')}</span>
        )}
        {!connected && <Badge tone="down">{t('Backend offline')}</Badge>}
        <ShutdownButton onStopped={onStopped} />
        <Button size="icon" variant="ghost" aria-label={t('Toggle theme')} onClick={toggleTheme}>
          {theme === 'dark' ? <Sun /> : <Moon />}
        </Button>
      </div>
    </header>
  );
}

function Toasts() {
  const toasts = useApp((s) => s.toasts);
  const dismiss = useApp((s) => s.dismissToast);
  const icons = { info: Info, warn: TriangleAlert, error: CircleAlert };
  const tones = { info: 'text-info', warn: 'text-warn', error: 'text-down' };
  return (
    // Under the top bar: at the bottom they would cover the close button of a position just opened.
    <div className="fixed top-14 right-4 max-sm:top-24 z-50 flex w-80 max-w-[calc(100vw-32px)] flex-col gap-2" role="status">
      {toasts.map((toast) => {
        const Icon = icons[toast.level];
        return (
          <div key={toast.id} className="flex items-start gap-2 rounded-md border border-line bg-surface-2 p-3 text-[13px]">
            <Icon className={cn('mt-0.5 size-4 shrink-0', tones[toast.level])} />
            <span className="min-w-0 flex-1 break-words">{toast.message}</span>
            <button type="button" aria-label={t('Dismiss')} onClick={() => dismiss(toast.id)} className="text-ink-3 hover:text-ink">
              <X className="size-4" />
            </button>
          </div>
        );
      })}
    </div>
  );
}

/** The version sits in the bar, not floating over the page, so it can never cover a control. */
export function Footer() {
  const version = useApp((s) => s.version);
  return (
    <footer className="flex items-end gap-3 border-t border-line bg-surface px-4 py-1.5 text-[11px] text-ink-3">
      <p className="min-w-0 flex-1 text-center" data-testid="dyor-notice">{t(DYOR_NOTICE)}</p>
      {version && <span className="num shrink-0" title={t('MochiPrep version')} data-testid="app-version">v{version}</span>}
    </footer>
  );
}

export function Shell({ children }: { children: ReactNode }) {
  const [closed, setClosed] = useState(false);
  if (closed) return (
    <main className="grid h-full place-content-center gap-2 px-5 text-center" role="status">
      <h1 className="text-xl font-semibold">{t('MochiPrep is closed')}</h1>
      <p className="text-sm text-ink-2">{t('Start the backend again, then reload this page to reconnect.')}</p>
    </main>
  );
  return (
    <div className="flex h-full max-lg:flex-col">
      <Sidebar />
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <UpdateBanner />
        <TopBar onStopped={() => { disconnectBackend(); setClosed(true); }} />
        <UnlockBanner />
        <main className="min-h-0 flex-1 overflow-y-auto p-4">
          <div className="mx-auto max-w-[1400px]">{children}</div>
        </main>
        <Footer />
      </div>
      <Toasts />
    </div>
  );
}

export function PageTitle({ title, description, action }: { title: string; description?: string; action?: ReactNode }) {
  return (
    <div className="mb-3 flex flex-wrap items-end justify-between gap-3">
      <div>
        <h1 className="text-lg font-semibold">{title}</h1>
        {description && <p className="mt-0.5 text-xs text-ink-3">{description}</p>}
      </div>
      {action}
    </div>
  );
}
