import { ClipboardCopy, Eye, EyeOff, RefreshCw } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { api } from '@/lib/api';
import { msg, t } from '@/lib/i18n';
import { attempt, useApp } from '@/store';
import type { NotificationSettings } from './NotificationsCard';
import { Button, Field, Input, type Tone } from './ui';
import { BuiltInHead } from './WebhookPage';

const RSS_GUIDE = 'https://github.com/rinnyanneko/MochiPrep/blob/main/docs/RSS.md';
/** Next to MochiPrep's own 8787. */
const USUAL_PORT = 8788;

/** Where a reader on one network finds the feed. `network` is null for this computer itself. */
export interface RssLink {
  network: string | null;
  url: string;
}

export function rssState({ rss, unreadable, locked }: Pick<NotificationSettings, 'rss' | 'unreadable' | 'locked'>): { text: string; tone: Tone } {
  if (!rss) return { text: msg('Off'), tone: 'neutral' };
  if (locked) return { text: msg('Locked'), tone: 'warn' };
  if (unreadable.includes('rss')) return { text: msg('Unreadable'), tone: 'down' };
  return rss.problem ? { text: msg('Not available'), tone: 'down' } : { text: msg('On'), tone: 'up' };
}

/** The port as typed, or null when it is not one the backend takes. */
export function parsePort(text: string): number | null {
  const port = /^\d{4,5}$/.test(text.trim()) ? Number(text) : 0;
  return port >= 1024 && port <= 65535 ? port : null;
}

/** The feed's links while the owner has them on screen. They hold its key, so one that no longer
 * works is not left there, and an answer that comes after Hide is not shown. */
export class ShownLinks {
  private wanted = false;
  constructor(private readonly read: () => Promise<RssLink[]>, private readonly set: (links: RssLink[] | null) => void) {}
  show(): Promise<void> {
    this.wanted = true;
    return this.refresh();
  }
  hide() {
    this.wanted = false;
    this.set(null);
  }
  /** After the links changed: shows the new ones if the old ones were on screen. */
  async refresh(): Promise<void> {
    this.set(null);
    if (!this.wanted) return;
    try {
      const links = await this.read();
      if (this.wanted) this.set(links);
    } catch (error) {
      this.wanted = false;
      throw error;
    }
  }
}

interface ViewProps {
  settings: NotificationSettings;
  busy: boolean;
  /** Null while they are hidden: they hold the feed's key. */
  links: RssLink[] | null;
  /** Turns the feed on, or moves it to another port. */
  onPort(port: number): void;
  onTurnOff(): void;
  onShow(): void;
  onHide(): void;
  onCopy(link: RssLink): void;
  onNewLink(): void;
}

/** The feed's form, with no requests of its own. */
export function RssView({ settings, busy, links, onPort, onTurnOff, onShow, onHide, onCopy, onNewLink }: Readonly<ViewProps>) {
  // What is typed; null shows the saved port.
  const [typed, setTyped] = useState<string | null>(null);
  const { rss, locked } = settings;
  const unreadable = !locked && settings.unreadable.includes('rss');
  const disabled = busy || locked;
  const text = typed ?? String(rss?.port ?? USUAL_PORT);
  const port = parsePort(text);
  // A port that could not be opened may be free by now, so it can be asked for again.
  const usable = port !== null && (port !== rss?.port || !!rss.problem);
  return (
    <div className="space-y-4 border-t border-line px-5 py-4">
      <p className="text-xs text-ink-2">
        {t('Puts your notifications in a feed that an RSS reader on this computer or your network can follow. It holds the newest 100, and can be read only while MochiPrep is running. Choose which events it gets in Settings > Notifications.')}{' '}
        <a className="text-accent underline" href={RSS_GUIDE} target="_blank" rel="noreferrer">{t('Step-by-step guide')}</a>
      </p>
      {locked && <p className="text-xs text-warn">{t('Unlock your master password to send notifications or change channels.')}</p>}
      {unreadable && <p className="text-xs text-down">{t('The saved feed could not be read, so it is not available. Turn it off, then turn it on again.')}</p>}
      {rss?.problem && <p className="text-xs text-down" data-testid="rss-problem">{rss.problem}</p>}
      {!unreadable && (
        <div className="flex max-w-xl flex-wrap items-start gap-3">
          <Field label={t('Port')} hint={t('A number from 1024 to 65535 that no other program uses.')} className="min-w-40 flex-1">
            <Input inputMode="numeric" value={text} disabled={disabled} onChange={(e) => setTyped(e.target.value)} />
          </Field>
          <Button className="sm:mt-5" variant={rss ? 'secondary' : 'primary'} disabled={disabled || !usable} onClick={() => { if (port !== null) onPort(port); }}>{rss ? t('Save') : t('Turn on')}</Button>
        </div>
      )}
      {typeof rss?.port === 'number' && (
        <div className="space-y-2" data-testid="rss-links">
          <p className="text-[13px] font-semibold">{t('Link')}</p>
          {links ? (
            <>
              <ul className="space-y-2">
                {links.map((link) => (
                  <li key={link.url} className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs">
                    <span className="w-60 shrink-0 text-ink-3">{link.network ?? t('Only on this computer')}</span>
                    <code className="num min-w-0 flex-1 basis-72 break-all text-ink-2">{link.url}</code>
                    <Button size="sm" aria-label={t('Copy the link for {network}', { network: link.network ?? t('Only on this computer') })} onClick={() => onCopy(link)}><ClipboardCopy /> {t('Copy')}</Button>
                  </li>
                ))}
              </ul>
              <p className="text-xs text-ink-3">{t('On another device, use the link of the network it is on. A link stops working when this computer gets another address; copy the new one here then.')}</p>
            </>
          ) : (
            <p className="text-xs text-ink-3">{t('Hidden, because it works like a password.')}</p>
          )}
          <div className="flex flex-wrap gap-2">
            {links
              ? <Button size="sm" onClick={onHide}><EyeOff /> {t('Hide')}</Button>
              : <Button size="sm" disabled={busy} onClick={onShow}><Eye /> {t('Show the link')}</Button>}
            <Button size="sm" disabled={busy} onClick={onNewLink}><RefreshCw /> {t('Make a new link')}</Button>
          </div>
          <p className="text-xs text-ink-3">{t('With a new link the old one stops working at once. The entries stay.')}</p>
        </div>
      )}
      <div className="space-y-1 text-xs text-warn">
        <p>{t('Anyone on your network who has the link can read your notifications, and they are not encrypted on the way. Use this only on a network you trust.')}</p>
        <p>{t('Windows may ask whether to allow access: choose private networks. Other devices can read the feed only if Windows also has your network set to Private, not Public.')}</p>
      </div>
      {rss && (
        <div className="space-y-1">
          <Button size="sm" variant="danger" disabled={disabled} onClick={onTurnOff}>{t('Turn off')}</Button>
          <p className="text-xs text-ink-3">{t('This closes the port and deletes the link and the entries.')}</p>
        </div>
      )}
    </div>
  );
}

export function RssPage({ settings, onScreen, onChanged, onBack }: Readonly<{ settings: NotificationSettings; onScreen: boolean; onChanged(): void; onBack(): void }>) {
  const toast = useApp((s) => s.toast);
  const [busy, setBusy] = useState(false);
  const [links, setLinks] = useState<RssLink[] | null>(null);
  const shown = useRef(new ShownLinks(async () => (await api.get<{ links: RssLink[] }>('/settings/notifications/rss/links')).links, setLinks));
  // The page stays mounted when the owner leaves it, and must not have the key up when they return.
  useEffect(() => {
    if (!onScreen) shown.current.hide();
  }, [onScreen]);
  const run = async (work: () => Promise<unknown>, done?: string) => {
    setBusy(true);
    const result = await attempt(async () => {
      await work();
      return true;
    });
    setBusy(false);
    onChanged();
    if (result && done) toast('info', done);
  };
  const relink = (work: () => Promise<unknown>, done: string) =>
    run(async () => {
      await work();
      await shown.current.refresh();
    }, done);
  const copy = (link: RssLink) =>
    attempt(async () => {
      await navigator.clipboard.writeText(link.url);
      toast('info', t('Link copied'));
    });
  const turnOff = () =>
    run(async () => {
      await api.del('/settings/notifications/rss');
      shown.current.hide();
    }, t('RSS feed turned off'));
  return (
    <>
      <BuiltInHead name={t('RSS feed')} state={rssState(settings)} onBack={onBack} />
      <RssView
        // Its port field starts over when the feed is turned on or off, or moved.
        key={settings.rss?.port ?? 'off'}
        settings={settings}
        busy={busy}
        links={settings.rss ? links : null}
        onPort={(port) => void relink(() => api.put('/settings/notifications/rss', { port }), settings.rss ? t('Settings saved.') : t('RSS feed turned on'))}
        onTurnOff={() => void turnOff()}
        onShow={() => void run(() => shown.current.show())}
        onHide={() => shown.current.hide()}
        onCopy={(link) => void copy(link)}
        onNewLink={() => void relink(() => api.post('/settings/notifications/rss/key'), t('The feed has a new link'))}
      />
    </>
  );
}
