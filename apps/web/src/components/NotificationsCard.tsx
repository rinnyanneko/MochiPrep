import { Send, Trash2 } from 'lucide-react';
import { useEffect, useState } from 'react';
import { Badge, Button, Card, CardHeader, Field, Input } from '@/components/ui';
import { api } from '@/lib/api';
import { attempt, useApp, useQuery } from '@/store';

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
}

export const NOTIFY_EVENT_LABELS: { key: keyof NotifyEvents; label: string }[] = [
  { key: 'agentPaused', label: 'An agent auto-pauses after errors' },
  { key: 'syncLost', label: 'An exchange sync is lost and agents pause' },
  { key: 'reconnectFailed', label: 'A saved exchange key cannot reconnect' },
  { key: 'positionChanged', label: 'An exchange position opens, changes size or closes (fills, stops, take-profits, manual trades)' },
];

interface TestResult {
  channel: 'discord' | 'telegram';
  ok: boolean;
  error: string | null;
}

/** One line per channel, as the test toast says it. */
export function testSummary(results: TestResult[]): string {
  const name = (c: TestResult['channel']) => (c === 'discord' ? 'Discord' : 'Telegram');
  return results.map((r) => (r.ok ? `${name(r.channel)}: sent` : `${name(r.channel)}: failed (${r.error ?? 'unknown'})`)).join(' · ');
}

export function NotificationsCard() {
  const { data, error, reload } = useQuery(() => api.get<NotificationSettings>('/settings/notifications'), [], ['vault']);
  const [discordUrl, setDiscordUrl] = useState('');
  const [token, setToken] = useState('');
  const [chatId, setChatId] = useState('');
  const [busy, setBusy] = useState(false);
  // The toggles as last set here: a second click before the reload lands builds on the first.
  const [events, setEvents] = useState<NotifyEvents | null>(null);
  useEffect(() => setEvents(data?.events ?? null), [data]);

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
      useApp.getState().toast('info', 'Discord webhook saved');
    });
  const saveTelegram = () =>
    run(() => api.put<NotificationSettings>('/settings/notifications/telegram', { token, chatId }), () => {
      setToken('');
      setChatId('');
      useApp.getState().toast('info', 'Telegram bot saved');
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
      if (saved === undefined) setEvents(data?.events ?? null);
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
        title="Notifications"
        description="Sends alerts to Discord or Telegram from this computer, so you hear about them away from the screen. They are sent only while MochiPrep is running and online. The webhook URL and bot token are saved like AI keys: encrypted once a master password is set, and never sent back to the browser."
        action={(data?.discord || data?.telegram) && !data.locked ? <Button size="sm" disabled={busy} onClick={test}><Send /> Send test</Button> : undefined}
      />
      {error && <p className="px-5 pb-4 text-sm text-down">{error}</p>}
      {data?.locked && <p className="px-5 pb-3 text-xs text-warn">Unlock your master password to send notifications or change channels.</p>}
      {data && (
        <div className="space-y-4 px-5 pb-4">
          <div className="space-y-2">
            <p className="flex items-center gap-2 text-[13px] font-semibold">Discord {data.discord && <Badge tone="up">Set up</Badge>}</p>
            {data.discord ? (
              <Button size="sm" disabled={busy || data.locked} onClick={() => remove('discord')}><Trash2 /> Remove Discord</Button>
            ) : (
              <div className="flex flex-wrap items-end gap-3">
                <Field label="Webhook URL" hint="Channel settings → Integrations → Webhooks → Copy Webhook URL" className="min-w-72 flex-1">
                  <Input type="password" autoComplete="off" value={discordUrl} disabled={busy || data.locked} onChange={(e) => setDiscordUrl(e.target.value)} placeholder="https://discord.com/api/webhooks/…" />
                </Field>
                <Button disabled={busy || data.locked || !discordUrl.trim()} onClick={saveDiscord}>Save Discord</Button>
              </div>
            )}
          </div>
          <div className="space-y-2">
            <p className="flex items-center gap-2 text-[13px] font-semibold">
              Telegram {data.telegram && <Badge tone="up">Set up</Badge>}
              {data.telegramChatId && <span className="text-xs font-normal text-ink-3">chat {data.telegramChatId}</span>}
            </p>
            {data.telegram ? (
              <Button size="sm" disabled={busy || data.locked} onClick={() => remove('telegram')}><Trash2 /> Remove Telegram</Button>
            ) : (
              <div className="flex flex-wrap items-end gap-3">
                <Field label="Bot token" hint="From @BotFather" className="min-w-60 flex-1">
                  <Input type="password" autoComplete="off" value={token} disabled={busy || data.locked} onChange={(e) => setToken(e.target.value)} placeholder="123456:ABC…" />
                </Field>
                <Field label="Chat id" hint="Your user or group id, or @channel" className="w-48">
                  <Input value={chatId} disabled={busy || data.locked} onChange={(e) => setChatId(e.target.value)} />
                </Field>
                <Button disabled={busy || data.locked || !token.trim() || !chatId.trim()} onClick={saveTelegram}>Save Telegram</Button>
              </div>
            )}
          </div>
          <fieldset className="space-y-1.5">
            <legend className="mb-1 text-[13px] font-semibold">Send when</legend>
            {NOTIFY_EVENT_LABELS.map(({ key, label }) => (
              <label key={key} className="flex items-start gap-2 text-xs text-ink-2">
                <input type="checkbox" className="mt-0.5 accent-[var(--accent)]" checked={(events ?? data.events)[key]} disabled={busy} onChange={(e) => toggle(key, e.target.checked)} />
                {label}
              </label>
            ))}
          </fieldset>
        </div>
      )}
    </Card>
  );
}
