import { Download, Settings2, ShieldAlert, Trash2, TriangleAlert, Upload } from 'lucide-react';
import { useRef, useState, type ChangeEvent, type ReactNode } from 'react';
import {
  pluginTrustPhrase,
  type InstalledIntegration,
  type IntegrationAccess,
  type IntegrationList,
  type IntegrationUpload,
  type PendingIntegration,
  type PluginCatalog,
} from '@mochiprep/shared';
import { api } from '@/lib/api';
import { attempt, useApp, useQuery } from '@/store';
import { msg, t } from '@/lib/i18n';
import { MAX_PACKAGE_BYTES, MakerBadge, NOT_AFFILIATED, PluginKey } from './ExchangesCard';
import { IntegrationBadges, IntegrationPage, IntegrationTrouble, scopeText, type IntegrationActions } from './IntegrationPage';
import type { NotificationSettings } from './NotificationsCard';
import { RssPage, rssState } from './RssPage';
import { Badge, Button, Card, CardHeader, Dialog, Field, Input, type Tone } from './ui';
import { WebhookPage, webhookState } from './WebhookPage';

/** Shown before every approval, official or not. */
export const FULL_ACCESS_WARNING = msg(
  'This plugin runs as you, with no sandbox. It can read everything MochiPrep stores on this computer, including keys not sealed by a master password.',
);

/** What a plugin could do by itself, as it relays the confirmation too. */
const CONFIRMS_ITSELF = new Set(['act_confirmed', 'instruct', 'settings']);

/** Something MochiPrep connects to by itself, listed like a plugin and with a page of its own. */
export interface BuiltIn {
  /** Starts with `builtin:`, which no plugin id can. */
  id: string;
  name: string;
  state: { text: string; tone: Tone };
  page: ReactNode;
}

/** The built-in rows and their pages. Every page stays mounted, so going back keeps what was typed. */
export function BuiltInView({ items, open, hidden, onOpen }: Readonly<{ items: BuiltIn[]; open: string | null; hidden: boolean; onOpen(id: string): void }>) {
  return (
    <>
      <div hidden={hidden} data-testid="built-in">
        {items.map((item) => (
          <div key={item.id} className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3" data-testid="built-in-row">
            <span className="font-semibold">{item.name}</span>
            <Badge>{t('Built in')}</Badge>
            <Badge tone={item.state.tone}>{t(item.state.text)}</Badge>
            <Button size="sm" className="ml-auto" aria-label={t('Settings for {name}', { name: item.name })} onClick={() => onOpen(item.id)}><Settings2 /> {t('Settings')}</Button>
          </div>
        ))}
      </div>
      {items.map((item) => <div key={item.id} hidden={item.id !== open} data-testid="built-in-page">{item.page}</div>)}
    </>
  );
}

interface ViewProps extends IntegrationActions {
  list: IntegrationList;
  /** The official plugins on offer; null until they are known. */
  catalog: PluginCatalog | null;
  busy: boolean;
  onInstall(id: string): void;
  /** The plugin whose page is open, if one is. */
  open: string | null;
  onOpen(id: string | null): void;
  /** Set while a built-in page is open in the list's place. */
  hidden?: boolean;
}

/** The list and each plugin's page, with no requests of its own. Every page stays mounted, so going back keeps what was typed. */
export function IntegrationsView({ list, catalog, busy, open, onOpen, hidden, onInstall, ...actions }: Readonly<ViewProps>) {
  const shown = list.installed.some((plugin) => plugin.id === open) ? open : null;
  const offered = catalog?.available ?? [];
  const missing = offered.filter((entry) => !list.installed.some((plugin) => plugin.id === entry.id));
  const updateTo = (plugin: InstalledIntegration) =>
    plugin.official ? offered.find((entry) => entry.id === plugin.id && entry.version !== plugin.version)?.version : undefined;
  return (
    <>
      <div hidden={hidden || shown !== null} data-testid="integrations">
        {!list.installed.length && !missing.length && <p className="border-t border-line px-5 py-3 text-xs text-ink-3">{t('No integration plugins are installed.')}</p>}
        {list.installed.map((plugin) => {
          const version = updateTo(plugin);
          return (
          <div key={plugin.id} className="space-y-1.5 border-t border-line px-5 py-3" data-testid="integration-row">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-semibold">{plugin.name}</span>
              <IntegrationBadges plugin={plugin} />
              <span className="ml-auto flex gap-1">
                {version && <Button size="sm" variant="primary" disabled={busy} onClick={() => onInstall(plugin.id)}><Download /> {t('Update to {version}', { version })}</Button>}
                <Button size="sm" aria-label={t('Settings for {name}', { name: plugin.name })} onClick={() => onOpen(plugin.id)}><Settings2 /> {t('Settings')}</Button>
              </span>
            </div>
            <IntegrationTrouble plugin={plugin} />
          </div>
          );
        })}
        {missing.map((entry) => (
          <div key={entry.id} className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3" data-testid="integration-offered">
            <span className="font-semibold">{entry.name}</span>
            <span className="num text-xs text-ink-3">{entry.version}</span>
            <MakerBadge official />
            <Button size="sm" variant="primary" className="ml-auto" disabled={busy} aria-label={t('Install {name}', { name: entry.name })} onClick={() => onInstall(entry.id)}><Download /> {t('Install')}</Button>
          </div>
        ))}
        {catalog?.error && <p className="border-t border-line px-5 py-3 text-xs text-warn" data-testid="catalog-error">{catalog.error}</p>}
      </div>
      {list.installed.map((plugin) => (
        <IntegrationPage key={plugin.id} plugin={plugin} locked={list.locked} busy={busy} hidden={plugin.id !== shown} onBack={() => onOpen(null)} {...actions} />
      ))}
    </>
  );
}

interface ApprovalProps {
  pending: PendingIntegration;
  phrase: string;
  busy: boolean;
  onPhrase(value: string): void;
  onApprove(): void;
  onCancel(): void;
}

/** The approval step. What a plugin may do is the owner's choice, whoever made it; a key not from MochiPrep also needs its phrase typed. */
export function IntegrationApproval({ pending, phrase, busy, onPhrase, onApprove, onCancel }: Readonly<ApprovalProps>) {
  const expected = pending.official ? '' : pluginTrustPhrase(pending.keyId);
  return (
    <>
      <div className="mb-3 flex items-start gap-2 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down" data-testid="full-access-warning">
        <TriangleAlert className="mt-0.5 size-4 shrink-0" />
        <div className="space-y-1">
          <p>{t(FULL_ACCESS_WARNING)}</p>
          {!pending.official && <p>{t('It is not made by MochiPrep. Only use plugins from publishers you trust.')}</p>}
        </div>
      </div>
      <div className="mb-3 space-y-1 text-[13px] text-ink-2">
        <div className="flex items-center gap-2">
          <span className="font-semibold">{pending.name}</span> <span className="num text-ink-3">{pending.version}</span>
          <MakerBadge official={pending.official} />
        </div>
        <div>{t('It asks to:')}</div>
        <ul className="list-disc pl-5" data-testid="integration-permissions">
          {pending.scopes.map((scope) => (
            <li key={scope}>{scopeText(scope)} {pending.newScopes.includes(scope) && <Badge tone="warn">{t('New')}</Badge>}</li>
          ))}
          {!pending.scopes.length && <li>{t('nothing')}</li>}
        </ul>
        {pending.scopes.some((scope) => CONFIRMS_ITSELF.has(scope)) && (
          <p className="text-xs text-warn">{t('This plugin passes on both your command and your confirmation, so it could confirm one itself. Only approve it if you trust its publisher to trade for you.')}</p>
        )}
        <div data-testid="plugin-domains">{t('Says it connects to: {domains}', { domains: pending.domains.length ? pending.domains.join(', ') : t('no sites') })}</div>
        {!pending.official && (
          <>
            <PluginKey plugin={pending} />
            <p className="text-[11px] text-ink-3">{t('A key id is chosen by whoever made the key. Compare the whole publisher key with the one the publisher gave you.')}</p>
          </>
        )}
      </div>
      {!pending.official && (
        <Field label={t('Type {phrase} to confirm', { phrase: expected })}>
          <Input autoComplete="off" value={phrase} onChange={(e) => onPhrase(e.target.value)} aria-label={t('Plugin approval phrase')} />
        </Field>
      )}
      <div className="mt-4 flex justify-end gap-2">
        <Button disabled={busy} onClick={onCancel}>{t('Cancel')}</Button>
        <Button variant="danger" disabled={busy || phrase !== expected} onClick={onApprove}><ShieldAlert /> {t('Approve plugin')}</Button>
      </div>
    </>
  );
}

/** The list with one plugin as the backend just answered it. */
export const withInstalled = (list: IntegrationList, changed: InstalledIntegration): IntegrationList => ({
  ...list,
  installed: list.installed.map((plugin) => (plugin.id === changed.id ? changed : plugin)),
});

export function IntegrationsCard() {
  const toast = useApp((s) => s.toast);
  const tab = useApp((s) => s.tab);
  const { data: list, error, reload, update } = useQuery(() => api.get<IntegrationList>('/integrations'), [], ['integrations', 'vault']);
  // On its own: the download may be slow, and the installed plugins must not wait for it.
  const { data: catalog, reload: reloadCatalog } = useQuery(() => api.get<PluginCatalog>('/integrations/catalog'), []);
  // Also on its own: what is built in stays usable when the plugins cannot be listed.
  const { data: notifications, error: notificationsError, reload: reloadNotifications } = useQuery(() => api.get<NotificationSettings>('/settings/notifications'), [], ['vault']);
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState<PendingIntegration | null>(null);
  const [phrase, setPhrase] = useState('');
  const [removing, setRemoving] = useState<InstalledIntegration | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const picker = useRef<HTMLInputElement>(null);
  const approving = useRef(false);

  const run = async (action: () => Promise<unknown>): Promise<boolean> => {
    setBusy(true);
    const result = await attempt(async () => {
      await action();
      return true;
    });
    setBusy(false);
    reload();
    return !!result;
  };
  /** An action answered with the plugin as it now is. Shown at once, since the reload may be slow or fail. */
  const change = (action: () => Promise<InstalledIntegration>) =>
    run(async () => {
      const changed = await action();
      update((now) => withInstalled(now, changed));
    });
  const at = (id: string, what: string) => `/integrations/${encodeURIComponent(id)}${what}`;

  const retry = async (id: string) => {
    if (await run(() => api.post(at(id, '/retry')))) toast('info', t('Plugin restarted.'));
  };
  const configure = async ({ id, publisherKey }: InstalledIntegration, values: Record<string, string>) => {
    const saved = await change(() => api.put<InstalledIntegration>(at(id, '/config'), { publisherKey, values }));
    if (saved) toast('info', t('Settings saved.'));
    return saved;
  };
  const saveAccess = async ({ id, publisherKey }: InstalledIntegration, access: IntegrationAccess) => {
    const saved = await change(() => api.put<InstalledIntegration>(at(id, '/access'), { publisherKey, ...access }));
    if (saved) toast('info', t('Settings saved.'));
    return saved;
  };
  const remove = async () => {
    if (!removing) return;
    if (await run(() => api.del(at(removing.id, '')))) {
      setRemoving(null);
      setOpen(null);
      toast('info', t('Plugin removed.'));
    }
  };

  /** Takes a package from wherever `send` gets it: installed at once, or shown for approval. */
  const take = async (send: () => Promise<IntegrationUpload>) => {
    setBusy(true);
    const result = await attempt(send);
    setBusy(false);
    reload();
    if (!result) return;
    if ('pending' in result) {
      setPhrase('');
      setPending(result.pending);
    } else {
      toast('info', t('{name} installed.', { name: result.installed.name }));
    }
  };
  const install = async (id: string) => {
    await take(() => api.post<IntegrationUpload>('/integrations/install', { id }));
    reloadCatalog();
  };

  const choose = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;
    if (file.size > MAX_PACKAGE_BYTES) {
      toast('error', t('That file is larger than the 64 MiB a plugin package can be.'));
      return;
    }
    await take(() => api.upload<IntegrationUpload>('/integrations/upload', file));
  };

  const approve = async () => {
    if (!pending) return;
    approving.current = true;
    const approved = await run(() => api.post('/integrations/approve', { token: pending.token, confirmation: phrase }));
    approving.current = false;
    if (approved) {
      toast('info', t('{name} approved.', { name: pending.name }));
      setPending(null);
      setPhrase('');
    }
  };
  // Closed while the approval is out, a refused approval would leave no way to approve the
  // upload the server still holds without uploading it again.
  const closePending = () => {
    if (!approving.current) setPending(null);
  };

  const builtIn: BuiltIn[] = notifications ? [
    { id: 'builtin:webhook', name: t('Discord webhook'), state: webhookState(notifications), page: <WebhookPage settings={notifications} onChanged={reloadNotifications} onBack={() => setOpen(null)} /> },
    { id: 'builtin:rss', name: t('RSS feed'), state: rssState(notifications), page: <RssPage settings={notifications} onScreen={tab === 'integrations' && open === 'builtin:rss'} onChanged={reloadNotifications} onBack={() => setOpen(null)} /> },
  ] : [];
  const builtInOpen = builtIn.some((item) => item.id === open);
  const pageOpen = builtInOpen || !!list?.installed.some((plugin) => plugin.id === open);

  return (
    <Card>
      <input ref={picker} type="file" accept=".mochiplugin" className="hidden" aria-label={t('Integration package')} onChange={choose} />
      <div hidden={pageOpen}>
        <CardHeader
          title={t('Integrations')}
          description={t('Places MochiPrep can send your notifications to. What is not built in is a plugin, which runs as a separate program and can also take commands. Choose what goes where in Settings > Notifications.')}
          action={<Button disabled={busy} onClick={() => picker.current?.click()}><Upload /> {t('Upload plugin')}</Button>}
        />
      </div>
      {notificationsError && <p className="border-t border-line px-5 py-3 text-xs text-down">{notificationsError}</p>}
      <BuiltInView items={builtIn} open={open} hidden={pageOpen} onOpen={setOpen} />
      {error && <p className="border-t border-line px-5 py-3 text-xs text-down">{error}</p>}
      {list && (
        <IntegrationsView
          list={list}
          catalog={catalog}
          busy={busy}
          open={open}
          onOpen={setOpen}
          hidden={builtInOpen}
          onInstall={(id) => void install(id)}
          onEnable={(id, enabled) => void change(() => api.put<InstalledIntegration>(at(id, '/enabled'), { enabled }))}
          onRetry={retry}
          onRemove={setRemoving}
          onConfigure={configure}
          onAccess={saveAccess}
        />
      )}
      <div hidden={pageOpen}>
        <p className="border-t border-line px-5 py-3 text-xs text-ink-3">{t(NOT_AFFILIATED)}</p>
      </div>
      {pending && (
        <Dialog open onOpenChange={closePending} title={t('Trust {name}?', { name: pending.name })}>
          <IntegrationApproval pending={pending} phrase={phrase} busy={busy} onPhrase={setPhrase} onApprove={approve} onCancel={closePending} />
        </Dialog>
      )}
      {removing && (
        <Dialog open onOpenChange={() => setRemoving(null)} title={t('Remove {name}?', { name: removing.name })}>
          <p className="text-[13px] text-ink-2">{t('This deletes the plugin, its saved settings, its access list and the notification routes to it.')}</p>
          <div className="mt-4 flex justify-end gap-2">
            <Button onClick={() => setRemoving(null)}>{t('Cancel')}</Button>
            <Button variant="danger" disabled={busy} onClick={remove}><Trash2 /> {t('Remove plugin')}</Button>
          </div>
        </Dialog>
      )}
    </Card>
  );
}
