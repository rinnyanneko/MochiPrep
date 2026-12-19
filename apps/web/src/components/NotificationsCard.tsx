import { Send, Trash2 } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { Badge, Button, Card, CardHeader, Field, Input, Select } from '@/components/ui';
import { api } from '@/lib/api';
import { attempt, useApp, useQuery } from '@/store';
import { msg, t } from '@/lib/i18n';

export type Delivery = 'off' | 'on' | 'ping';
export type Destination = 'desktop' | 'discord' | 'telegram';
export type EventRoute = Record<Destination, Delivery> & {
  /** The integration plugins' destinations, by `PluginDestination.key`. One not listed is off. */
  plugins?: Record<string, Delivery>;
};
/** A place an integration plugin can post to, and how it can deliver there. */
export interface PluginDestination {
  key: string;
  plugin: string;
  name: string;
  private: boolean;
  deliveries: Exclude<Delivery, 'off'>[];
}
export type NotifyEvent = 'agentPaused' | 'syncLost' | 'reconnectFailed' | 'positionChanged' | 'signalNew' | 'ipRefused';

/** Where each event goes, and whom a ping mentions. */
export type NotifyRouting = Record<NotifyEvent, EventRoute> & {
  pingDiscord: string[];
  pingTelegram: string[];
  lookupPublicIp: boolean;
};

/** What `/api/settings/notifications` answers. It never holds a webhook URL or bot token. */
export interface NotificationSettings {
  discord: boolean;
  telegram: boolean;
  telegramChatId: string | null;
  /** The saved Telegram chat is a private one: a ping there rings instead of mentioning. */
  telegramPrivate: boolean;
  routing: NotifyRouting;
  locked: boolean;
  /** Saved but unreadable even unlocked (a damaged row): nothing is sent to it, and it can only be removed. */
  unreadable: ('discord' | 'telegram')[];
  plugins: PluginDestination[];
}

export const NOTIFY_EVENT_LABELS: { key: NotifyEvent; label: string }[] = [
  { key: 'agentPaused', label: msg('An agent auto-pauses after errors') },
  { key: 'syncLost', label: msg('An exchange sync is lost and agents pause') },
  { key: 'reconnectFailed', label: msg('A saved exchange key cannot reconnect') },
  { key: 'positionChanged', label: msg('An exchange position opens, changes size or closes (fills, stops, take-profits, manual trades)') },
  { key: 'signalNew', label: msg('An agent suggests a trade') },
  { key: 'ipRefused', label: msg("An exchange refuses the key's IP address") },
];

/** The launcher's notifications have no one to ping. */
export function deliveryOptions(destination: Destination): Delivery[] {
  return destination === 'desktop' ? ['off', 'on'] : ['off', 'on', 'ping'];
}

export function setDelivery(routing: NotifyRouting, event: NotifyEvent, destination: Destination, delivery: Delivery): NotifyRouting {
  return { ...routing, [event]: { ...routing[event], [destination]: delivery } };
}

/** How an event reaches a plugin's destination. */
export const deliveryOf = (route: EventRoute, key: string): Delivery => route.plugins?.[key] ?? 'off';

/** Off, what the destination offers, and what is saved now even if it no longer offers that. */
export function pluginOptions(place: PluginDestination, current: Delivery): Delivery[] {
  return (['off', 'on', 'ping'] as const).filter((d) => d === 'off' || d === current || place.deliveries.includes(d));
}

/** Changes one plugin destination; the routes of any not shown now stay. */
export function setPluginDelivery(routing: NotifyRouting, event: NotifyEvent, key: string, delivery: Delivery): NotifyRouting {
  const route = routing[event];
  return { ...routing, [event]: { ...route, plugins: { ...route.plugins, [key]: delivery } } };
}

const placeName = (place: PluginDestination) => `${place.plugin} · ${place.name}`;

/** Ids typed as a comma list, blanks dropped. The backend checks each is a number. */
export function parsePingIds(text: string): string[] {
  return text.split(',').map((id) => id.trim()).filter(Boolean);
}

/** What a ping-id field shows after the settings reload: the saved ids, unless the owner is
 * typing there (another field's save reloads the card too). */
export function pingDraft(draft: string, editing: boolean, saved: string[]): string {
  return editing ? draft : saved.join(', ');
}

/** Counts routing saves in flight. Settings loaded meanwhile may predate the save, so they are
 * not shown: the save's own answer is, then a fresh load. */
export class SaveGate {
  private pending = 0;
  begin() {
    this.pending += 1;
  }
  end() {
    this.pending = Math.max(0, this.pending - 1);
  }
  acceptsLoad() {
    return this.pending === 0;
  }
}

const DELIVERY_LABELS: Record<Delivery, string> = { off: msg('Off'), on: msg('On'), ping: msg('Ping') };

interface TestResult {
  /** `discord`, `telegram`, or a plugin destination's key. */
  channel: string;
  ok: boolean;
  error: string | null;
}

/** One line per channel, as the test toast says it. */
export function testSummary(results: TestResult[], places: PluginDestination[] = []): string {
  const name = (channel: string) => {
    if (channel === 'discord') return 'Discord';
    if (channel === 'telegram') return 'Telegram';
    const place = places.find((p) => p.key === channel);
    return place ? placeName(place) : channel;
  };
  return results.map((r) => (r.ok ? t('{channel}: sent', { channel: name(r.channel) }) : t('{channel}: failed ({error})', { channel: name(r.channel), error: r.error ?? t('unknown') }))).join(' · ');
}

export function NotificationsCard() {
  const { data, error, reload } = useQuery(() => api.get<NotificationSettings>('/settings/notifications'), [], ['vault', 'integrations']);
  const [discordUrl, setDiscordUrl] = useState('');
  const [token, setToken] = useState('');
  const [chatId, setChatId] = useState('');
  const [busy, setBusy] = useState(false);
  // The routing as last set here: a second change before the reload lands builds on the first.
  const [routing, setRouting] = useState<NotifyRouting | null>(null);
  // The server's latest answer, for a failed save to fall back on: the render that started the
  // save may hold an older one.
  const confirmed = useRef<NotifyRouting | null>(null);
  const [pingDiscord, setPingDiscord] = useState('');
  const [pingTelegram, setPingTelegram] = useState('');
  // Which ping-id field holds text not saved yet.
  const editing = useRef({ pingDiscord: false, pingTelegram: false });
  const saves = useRef(new SaveGate());
  // Shows `next` as the server's routing, keeping ping ids still being typed.
  const show = (next: NotifyRouting | null) => {
    confirmed.current = next;
    setRouting(next);
    setPingDiscord((draft) => pingDraft(draft, editing.current.pingDiscord, next?.pingDiscord ?? []));
    setPingTelegram((draft) => pingDraft(draft, editing.current.pingTelegram, next?.pingTelegram ?? []));
  };
  useEffect(() => {
    if (saves.current.acceptsLoad()) show(data?.routing ?? null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [data]);

  const run = async <T,>(work: () => Promise<T>, done?: (value: T) => void) => {
    setBusy(true);
    const result = await attempt(work);
    setBusy(false);
    if (result !== undefined) {
      done?.(result);
      reload();
    }
  };
  const saveDiscord = () =>
    run(() => api.put<NotificationSettings>('/settings/notifications/discord', { url: discordUrl }), () => {
      setDiscordUrl('');
      useApp.getState().toast('info', t('Discord webhook saved'));
    });
  const saveTelegram = () =>
    run(() => api.put<NotificationSettings>('/settings/notifications/telegram', { token, chatId }), () => {
      setToken('');
      setChatId('');
      useApp.getState().toast('info', t('Telegram bot saved'));
    });
  const remove = (channel: 'discord' | 'telegram') => run(() => api.del<NotificationSettings>(`/settings/notifications/${channel}`));
  const saveRouting = (next: NotifyRouting) => {
    setRouting(next);
    void (async () => {
      setBusy(true);
      saves.current.begin();
      const saved = await attempt(() => api.put<NotificationSettings>('/settings/notifications/routing', next));
      saves.current.end();
      // The server's answer is what it stored; a failed save puts back what it last confirmed.
      // The reload after it supersedes any load that started before the save.
      if (saved === undefined) setRouting(confirmed.current);
      else show(saved.routing);
      setBusy(false);
      reload();
    })();
  };
  const change = (event: NotifyEvent, destination: Destination, delivery: Delivery) => {
    if (routing) saveRouting(setDelivery(routing, event, destination, delivery));
  };
  const changePlugin = (event: NotifyEvent, key: string, delivery: Delivery) => {
    if (routing) saveRouting(setPluginDelivery(routing, event, key, delivery));
  };
  // The ping-id fields stay usable during a save: leaving one saves it, and the next one must
  // still take what is typed into it.
  const savePings = (key: 'pingDiscord' | 'pingTelegram', text: string) => {
    editing.current[key] = false;
    if (!routing) return;
    const ids = parsePingIds(text);
    if (ids.join(',') !== routing[key].join(',')) saveRouting({ ...routing, [key]: ids });
  };
  const test = () =>
    run(
      () => api.post<TestResult[]>('/settings/notifications/test'),
      (results) => useApp.getState().toast(results.every((r) => r.ok) ? 'info' : 'error', testSummary(results, data?.plugins)),
    );

  return (
    <Card>
      <CardHeader
        title={t('Notifications')}
        description={t('Sends alerts to Discord or Telegram from this computer, so you hear about them away from the screen. They are sent only while MochiPrep is running and online. The webhook URL and bot token are saved like AI keys: encrypted once a master password is set, and never sent back to the browser.')}
        action={(data?.discord || data?.telegram || !!data?.plugins.length) && !data.locked ? <Button size="sm" disabled={busy} onClick={test}><Send /> {t('Send test')}</Button> : undefined}
      />
      {error && <p className="px-5 pb-4 text-sm text-down">{error}</p>}
      {data?.locked && <p className="px-5 pb-3 text-xs text-warn">{t('Unlock your master password to send notifications or change channels.')}</p>}
      {data && (
        <div className="space-y-4 px-5 pb-4">
          <div className="space-y-2">
            <p className="flex items-center gap-2 text-[13px] font-semibold">Discord {data.discord && (data.unreadable.includes('discord') ? <Badge tone="down">{t('Unreadable')}</Badge> : <Badge tone="up">{t('Set up')}</Badge>)}</p>
            {data.unreadable.includes('discord') && <p className="text-xs text-down">{t('This saved webhook could not be read, so nothing is sent to it. Remove it, then add it again.')}</p>}
            {data.discord ? (
              <Button size="sm" disabled={busy || data.locked} onClick={() => remove('discord')}><Trash2 /> {t('Remove Discord')}</Button>
            ) : (
              <div className="flex flex-wrap items-end gap-3">
                <Field label={t('Webhook URL')} hint={t('Channel settings → Integrations → Webhooks → Copy Webhook URL')} className="min-w-72 flex-1">
                  <Input type="password" autoComplete="off" value={discordUrl} disabled={busy || data.locked} onChange={(e) => setDiscordUrl(e.target.value)} placeholder="https://discord.com/api/webhooks/…" />
                </Field>
                <Button disabled={busy || data.locked || !discordUrl.trim()} onClick={saveDiscord}>{t('Save Discord')}</Button>
              </div>
            )}
          </div>
          <div className="space-y-2">
            <p className="flex items-center gap-2 text-[13px] font-semibold">
              Telegram {data.telegram && (data.unreadable.includes('telegram') ? <Badge tone="down">{t('Unreadable')}</Badge> : <Badge tone="up">{t('Set up')}</Badge>)}
              {data.telegramChatId && <span className="text-xs font-normal text-ink-3">{t('chat {id}', { id: data.telegramChatId })}</span>}
            </p>
            {data.unreadable.includes('telegram') && <p className="text-xs text-down">{t('This saved bot could not be read, so nothing is sent to it. Remove it, then add it again.')}</p>}
            {data.telegram ? (
              <Button size="sm" disabled={busy || data.locked} onClick={() => remove('telegram')}><Trash2 /> {t('Remove Telegram')}</Button>
            ) : (
              <div className="flex flex-wrap items-end gap-3">
                <Field label={t('Bot token')} hint={t('From @BotFather')} className="min-w-60 flex-1">
                  <Input type="password" autoComplete="off" value={token} disabled={busy || data.locked} onChange={(e) => setToken(e.target.value)} placeholder="123456:ABC…" />
                </Field>
                <Field label={t('Chat id')} hint={t('Your user or group id, or @channel')} className="w-48">
                  <Input value={chatId} disabled={busy || data.locked} onChange={(e) => setChatId(e.target.value)} />
                </Field>
                <Button disabled={busy || data.locked || !token.trim() || !chatId.trim()} onClick={saveTelegram}>{t('Save Telegram')}</Button>
              </div>
            )}
          </div>
          {(() => {
            const current = routing ?? data.routing;
            const destinations: { key: Destination; name: string }[] = [
              { key: 'desktop', name: t('Desktop') },
              ...(data.discord ? [{ key: 'discord' as const, name: 'Discord' }] : []),
              ...(data.telegram ? [{ key: 'telegram' as const, name: 'Telegram' }] : []),
            ];
            return (
              <div className="space-y-3">
                <p className="text-[13px] font-semibold">{t('Send when')}</p>
                <div className="overflow-x-auto">
                <table className="w-full text-xs text-ink-2">
                  <thead>
                    <tr>
                      <th className="text-left font-normal text-ink-3" />
                      {destinations.map((d) => <th key={d.key} className="px-2 text-left font-normal text-ink-3">{d.name}</th>)}
                      {data.plugins.map((p) => <th key={p.key} className="max-w-40 px-2 text-left font-normal break-words text-ink-3">{placeName(p)}</th>)}
                    </tr>
                  </thead>
                  <tbody>
                    {NOTIFY_EVENT_LABELS.map(({ key, label }) => (
                      <tr key={key}>
                        <td className="py-1 pr-2">{t(label)}</td>
                        {destinations.map((d) => (
                          <td key={d.key} className="px-2 py-1">
                            <Select
                              aria-label={`${t(label)} · ${d.name}`}
                              className="h-7 w-24 text-xs"
                              value={current[key][d.key]}
                              disabled={busy || data.locked}
                              onChange={(e) => change(key, d.key, e.target.value as Delivery)}
                            >
                              {deliveryOptions(d.key).map((o) => <option key={o} value={o}>{t(DELIVERY_LABELS[o])}</option>)}
                            </Select>
                          </td>
                        ))}
                        {data.plugins.map((p) => {
                          const value = deliveryOf(current[key], p.key);
                          return (
                            <td key={p.key} className="px-2 py-1">
                              <Select
                                aria-label={`${t(label)} · ${placeName(p)}`}
                                className="h-7 w-24 text-xs"
                                value={value}
                                disabled={busy || data.locked}
                                onChange={(e) => changePlugin(key, p.key, e.target.value as Delivery)}
                              >
                                {pluginOptions(p, value).map((o) => <option key={o} value={o}>{t(DELIVERY_LABELS[o])}</option>)}
                              </Select>
                            </td>
                          );
                        })}
                      </tr>
                    ))}
                  </tbody>
                </table>
                </div>
                <p className="text-xs text-ink-3">{t('Ping mentions the user ids below in a channel or group. In a private Telegram chat, "On" arrives silently and "Ping" with sound.')}</p>
                {!!data.plugins.length && <p className="text-xs text-ink-3">{t('Whom a plugin pings is set in Settings > Integrations.')}</p>}
                <div className="flex flex-wrap gap-3">
                  {data.discord && (
                    <Field label={t('Ping these Discord user ids')} hint={t('Comma separated. Developer Mode → right-click a user → Copy User ID')} className="min-w-60 flex-1">
                      <Input value={pingDiscord} disabled={data.locked} onChange={(e) => {
                          editing.current.pingDiscord = true;
                          setPingDiscord(e.target.value);
                        }} onBlur={() => savePings('pingDiscord', pingDiscord)} placeholder="123456789012345678" />
                    </Field>
                  )}
                  {data.telegram && !data.telegramPrivate && (
                    <Field label={t('Ping these Telegram user ids')} hint={t('Comma separated. Your numeric user id, not your @name')} className="min-w-60 flex-1">
                      <Input value={pingTelegram} disabled={data.locked} onChange={(e) => {
                          editing.current.pingTelegram = true;
                          setPingTelegram(e.target.value);
                        }} onBlur={() => savePings('pingTelegram', pingTelegram)} placeholder="123456789" />
                    </Field>
                  )}
                </div>
                <label className="flex items-start gap-2 text-xs text-ink-2">
                  <input type="checkbox" className="mt-0.5 accent-[var(--accent)]" checked={current.lookupPublicIp} disabled={busy || data.locked} onChange={(e) => saveRouting({ ...current, lookupPublicIp: e.target.checked })} />
                  {t("When an exchange refuses the key's IP without saying which, look up this computer's public IP (asks api.ipify.org)")}
                </label>
              </div>
            );
          })()}
        </div>
      )}
    </Card>
  );
}
