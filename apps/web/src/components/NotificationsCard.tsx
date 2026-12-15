import { Send, Trash2 } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { Badge, Button, Card, CardHeader, Field, Input } from '@/components/ui';
import { api } from '@/lib/api';
import { attempt, useApp, useQuery } from '@/store';
import { msg, t } from '@/lib/i18n';

export interface NotifyEvents {
  agentPaused: boolean;
  syncLost: boolean;
  reconnectFailed: boolean;
  positionChanged: boolean;
}

/** What `/api/settings/notifications` answers. It never holds a webhook URL or bot token. */
export interface NotificationSettings {
  discord: boolean;
  telegram: boolean;
  telegramChatId: string | null;
  events: NotifyEvents;
  locked: boolean;
  /** Saved but unreadable even unlocked (a damaged row): nothing is sent to it, and it can only be removed. */
  unreadable: ('discord' | 'telegram')[];
}

export const NOTIFY_EVENT_LABELS: { key: keyof NotifyEvents; label: string }[] = [
  { key: 'agentPaused', label: msg('An agent auto-pauses after errors') },
  { key: 'syncLost', label: msg('An exchange sync is lost and agents pause') },
  { key: 'reconnectFailed', label: msg('A saved exchange key cannot reconnect') },
  { key: 'positionChanged', label: msg('An exchange position opens, changes size or closes (fills, stops, take-profits, manual trades)') },
];

interface TestResult {
  channel: 'discord' | 'telegram';
  ok: boolean;
  error: string | null;
}

/** One line per channel, as the test toast says it. */
export function testSummary(results: TestResult[]): string {
  const name = (c: TestResult['channel']) => (c === 'discord' ? 'Discord' : 'Telegram');
  return results.map((r) => (r.ok ? t('{channel}: sent', { channel: name(r.channel) }) : t('{channel}: failed ({error})', { channel: name(r.channel), error: r.error ?? t('unknown') }))).join(' · ');
}

export function NotificationsCard() {
  const { data, error, reload } = useQuery(() => api.get<NotificationSettings>('/settings/notifications'), [], ['vault']);
  const [discordUrl, setDiscordUrl] = useState('');
  const [token, setToken] = useState('');
  const [chatId, setChatId] = useState('');
  const [busy, setBusy] = useState(false);
  // The toggles as last set here: a second click before the reload lands builds on the first.
  const [events, setEvents] = useState<NotifyEvents | null>(null);
  // The server's latest answer, for a failed save to fall back on: the render that started the
  // save may hold an older one.
  const confirmed = useRef<NotifyEvents | null>(null);
  useEffect(() => {
    confirmed.current = data?.events ?? null;
    setEvents(data?.events ?? null);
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
  const toggle = (key: keyof NotifyEvents, value: boolean) => {
    if (!events) return;
    const next = { ...events, [key]: value };
    setEvents(next);
    void (async () => {
      setBusy(true);
      const saved = await attempt(() => api.put<NotificationSettings>('/settings/notifications/events', next));
      setBusy(false);
      // A failed save puts back what the server last confirmed, and the reload settles any doubt.
      if (saved === undefined) setEvents(confirmed.current);
      reload();
    })();
  };
  const test = () =>
    run(
      () => api.post<TestResult[]>('/settings/notifications/test'),
      (results) => useApp.getState().toast(results.every((r) => r.ok) ? 'info' : 'error', testSummary(results)),
    );

  return (
    <Card>
      <CardHeader
        title={t('Notifications')}
        description={t('Sends alerts to Discord or Telegram from this computer, so you hear about them away from the screen. They are sent only while MochiPrep is running and online. The webhook URL and bot token are saved like AI keys: encrypted once a master password is set, and never sent back to the browser.')}
        action={(data?.discord || data?.telegram) && !data.locked ? <Button size="sm" disabled={busy} onClick={test}><Send /> {t('Send test')}</Button> : undefined}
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
          <fieldset className="space-y-1.5">
            <legend className="mb-1 text-[13px] font-semibold">{t('Send when')}</legend>
            {NOTIFY_EVENT_LABELS.map(({ key, label }) => (
              <label key={key} className="flex items-start gap-2 text-xs text-ink-2">
                <input type="checkbox" className="mt-0.5 accent-[var(--accent)]" checked={(events ?? data.events)[key]} disabled={busy} onChange={(e) => toggle(key, e.target.checked)} />
                {t(label)}
              </label>
            ))}
          </fieldset>
        </div>
      )}
    </Card>
  );
}
