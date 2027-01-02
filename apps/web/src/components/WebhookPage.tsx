import { ArrowLeft, Trash2 } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { api } from '@/lib/api';
import { msg, t } from '@/lib/i18n';
import { attempt, useApp } from '@/store';
import { parsePingIds, type NotificationSettings } from './NotificationsCard';
import { Badge, Button, Field, Input, type Tone } from './ui';

/** The heading of a built-in integration's page, laid out as a plugin's is. */
export function BuiltInHead({ name, state, onBack, children }: Readonly<{ name: string; state: { text: string; tone: Tone }; onBack(): void; children?: ReactNode }>) {
  return (
    <div className="space-y-2 px-5 py-3">
      <Button size="sm" variant="ghost" className="-ml-2" onClick={onBack}><ArrowLeft /> {t('All integrations')}</Button>
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-[15px] font-semibold">{name}</h2>
        <Badge>{t('Built in')}</Badge>
        <Badge tone={state.tone}>{t(state.text)}</Badge>
      </div>
      {children}
    </div>
  );
}

export function webhookState({ discord, unreadable }: Pick<NotificationSettings, 'discord' | 'unreadable'>): { text: string; tone: Tone } {
  if (unreadable.includes('discord')) return { text: msg('Unreadable'), tone: 'down' };
  return discord ? { text: msg('Set up'), tone: 'up' } : { text: msg('Not set up'), tone: 'neutral' };
}

/** Saves whom a ping mentions. The ids are saved as part of the whole routing, and the events may
 * have been changed in Settings > Notifications since this page was read: so it is read again. */
export async function savePings(ids: string[]): Promise<NotificationSettings> {
  const { routing } = await api.get<NotificationSettings>('/settings/notifications');
  return api.put<NotificationSettings>('/settings/notifications/routing', { ...routing, pingDiscord: ids });
}

interface ViewProps {
  settings: NotificationSettings;
  busy: boolean;
  /** Whether it was saved. */
  onSave(url: string): Promise<boolean>;
  onRemove(): void;
  onSavePings(ids: string[]): void;
}

/** The webhook's form, with no requests of its own. */
export function WebhookView({ settings, busy, onSave, onRemove, onSavePings }: Readonly<ViewProps>) {
  const [url, setUrl] = useState('');
  // What is typed; null shows the saved ids.
  const [pings, setPings] = useState<string | null>(null);
  const saved = settings.routing.pingDiscord;
  const disabled = busy || settings.locked;
  const changed = pings !== null && parsePingIds(pings).join(',') !== saved.join(',');
  return (
    <div className="space-y-4 border-t border-line px-5 py-4">
      <p className="text-xs text-ink-2">{t('Posts your notifications to one Discord channel, with no bot to set up. They are sent only while MochiPrep is running and online. The webhook URL is saved like an AI key: encrypted once a master password is set, and never sent back to the browser. Choose which events it gets in Settings > Notifications.')}</p>
      {settings.locked && <p className="text-xs text-warn">{t('Unlock your master password to send notifications or change channels.')}</p>}
      {settings.unreadable.includes('discord') && <p className="text-xs text-down">{t('This saved webhook could not be read, so nothing is sent to it. Remove it, then add it again.')}</p>}
      {settings.discord ? (
        <>
          <div className="flex max-w-xl flex-wrap items-start gap-3">
            <Field label={t('Ping these Discord user ids')} hint={t('Comma separated. Developer Mode → right-click a user → Copy User ID')} className="min-w-60 flex-1">
              <Input value={pings ?? saved.join(', ')} disabled={disabled} onChange={(e) => setPings(e.target.value)} placeholder="123456789012345678" />
            </Field>
            <Button className="sm:mt-5" disabled={disabled || !changed} onClick={() => onSavePings(parsePingIds(pings ?? ''))}>{t('Save')}</Button>
          </div>
          <Button size="sm" variant="danger" disabled={disabled} onClick={onRemove}><Trash2 /> {t('Remove webhook')}</Button>
        </>
      ) : (
        <div className="flex max-w-xl flex-wrap items-start gap-3">
          <Field label={t('Webhook URL')} hint={t('Channel settings → Integrations → Webhooks → Copy Webhook URL')} className="min-w-72 flex-1">
            <Input type="password" autoComplete="off" value={url} disabled={disabled} onChange={(e) => setUrl(e.target.value)} placeholder="https://discord.com/api/webhooks/…" />
          </Field>
          <Button className="sm:mt-5" disabled={disabled || !url.trim()} onClick={async () => { if (await onSave(url)) setUrl(''); }}>{t('Save')}</Button>
        </div>
      )}
    </div>
  );
}

export function WebhookPage({ settings, onChanged, onBack }: Readonly<{ settings: NotificationSettings; onChanged(): void; onBack(): void }>) {
  const toast = useApp((s) => s.toast);
  const [busy, setBusy] = useState(false);
  const run = async (work: () => Promise<unknown>, done: string): Promise<boolean> => {
    setBusy(true);
    const result = await attempt(async () => {
      await work();
      return true;
    });
    setBusy(false);
    onChanged();
    if (result) toast('info', done);
    return !!result;
  };
  return (
    <>
      <BuiltInHead name={t('Discord webhook')} state={webhookState(settings)} onBack={onBack} />
      <WebhookView
        settings={settings}
        busy={busy}
        onSave={(url) => run(() => api.put('/settings/notifications/discord', { url }), t('Discord webhook saved'))}
        onRemove={() => void run(() => api.del('/settings/notifications/discord'), t('Discord webhook removed'))}
        onSavePings={(ids) => void run(() => savePings(ids), t('Settings saved.'))}
      />
    </>
  );
}
