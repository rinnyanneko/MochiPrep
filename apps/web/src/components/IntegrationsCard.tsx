import { Plus, RotateCcw, ShieldAlert, Trash2, TriangleAlert, Upload, X } from 'lucide-react';
import { useRef, useState, type ChangeEvent } from 'react';
import {
  pluginTrustPhrase,
  type InstalledIntegration,
  type IntegrationAccess,
  type IntegrationList,
  type IntegrationUpload,
  type PendingIntegration,
} from '@mochiprep/shared';
import { api } from '@/lib/api';
import { attempt, useApp, useQuery } from '@/store';
import { msg, t } from '@/lib/i18n';
import { MAX_PACKAGE_BYTES, PluginKey, STATE_LABEL } from './ExchangesCard';
import { Badge, Button, Card, CardHeader, Dialog, Field, Input, type Tone } from './ui';

/** Shown before every approval, official or not. */
export const FULL_ACCESS_WARNING = msg(
  'This plugin runs as you, with no sandbox. It can read everything MochiPrep stores on this computer, including keys not sealed by a master password.',
);

const STATE: Record<InstalledIntegration['state'], { text: string; tone: Tone }> = {
  ...STATE_LABEL,
  disabled: { text: msg('Off'), tone: 'neutral' },
  locked: { text: msg('Locked'), tone: 'warn' },
  needs_config: { text: msg('Needs settings'), tone: 'warn' },
};
const CONNECTION: Record<NonNullable<InstalledIntegration['connection']>['state'], { text: string; tone: Tone }> = {
  connected: { text: msg('Connected'), tone: 'up' },
  reconnecting: { text: msg('Reconnecting'), tone: 'warn' },
  refused: { text: msg('Refused'), tone: 'down' },
};
const SCOPE: Record<string, string> = {
  notify: msg('Send your notifications'),
  read: msg('See your accounts, positions and agents'),
  act: msg('Pause agents, stop everything, disarm and dismiss suggestions'),
  act_confirmed: msg('Start agents, close positions and execute suggestions'),
  instruct: msg('Send messages to your agents'),
  settings: msg('Switch agents between AUTO and SIGNAL'),
};
/** What a plugin could do by itself, as it relays the confirmation too. */
const CONFIRMS_ITSELF = new Set(['act_confirmed', 'instruct', 'settings']);
const scopeText = (scope: string) => (Object.hasOwn(SCOPE, scope) ? t(SCOPE[scope]!) : scope);

/** The fields with something typed in: an empty one keeps what is saved, which the page never sees. One an update dropped is left out. */
export function typedValues(draft: Record<string, string>, fields: InstalledIntegration['configFields']): Record<string, string> {
  return Object.fromEntries(fields.map(({ name }) => [name, (draft[name] ?? '').trim()] as const).filter(([, value]) => value));
}

/** The list as it is saved: trimmed, without rows left wholly empty. One with a name but no id stays, so the backend says what is missing. */
export function cleanAccess(access: IntegrationAccess): IntegrationAccess {
  const trimmed = <T extends { id: string; label: string }>(rows: T[]) =>
    rows.map((row) => ({ ...row, id: row.id.trim(), label: row.label.trim() })).filter((row) => row.id || row.label);
  return { users: trimmed(access.users), chats: trimmed(access.chats) };
}

const replaceAt = <T,>(rows: T[], at: number, change: Partial<T>) => rows.map((row, i) => (i === at ? { ...row, ...change } : row));

/** Whom the plugin may serve, and where. */
export function AccessEditor({ access, busy, onSave }: Readonly<{ access: IntegrationAccess; busy: boolean; onSave(access: IntegrationAccess): Promise<boolean> }>) {
  const [draft, setDraft] = useState(access);
  const changed = JSON.stringify(cleanAccess(draft)) !== JSON.stringify(access);
  const setUsers = (users: IntegrationAccess['users']) => setDraft({ ...draft, users });
  const setChats = (chats: IntegrationAccess['chats']) => setDraft({ ...draft, chats });
  return (
    <div className="space-y-3" data-testid="integration-access">
      <div className="space-y-1.5">
        <p className="text-[13px] font-semibold">{t('People')}</p>
        {draft.users.map((user, i) => (
          <div key={i} className="flex flex-wrap items-center gap-2">
            <Input className="w-48" value={user.id} disabled={busy} placeholder={t('User id')} aria-label={t('User id')} onChange={(e) => setUsers(replaceAt(draft.users, i, { id: e.target.value }))} />
            <Input className="w-40" value={user.label} disabled={busy} placeholder={t('Name')} aria-label={t('Name')} onChange={(e) => setUsers(replaceAt(draft.users, i, { label: e.target.value }))} />
            <label className="flex items-center gap-1.5 text-xs text-ink-2">
              <input type="checkbox" className="accent-[var(--accent)]" checked={user.ping} disabled={busy} onChange={(e) => setUsers(replaceAt(draft.users, i, { ping: e.target.checked }))} />
              {t('Ping')}
            </label>
            <Button size="sm" variant="ghost" disabled={busy} aria-label={t('Remove')} onClick={() => setUsers(draft.users.filter((_, at) => at !== i))}><X /></Button>
          </div>
        ))}
        <Button size="sm" disabled={busy} onClick={() => setUsers([...draft.users, { id: '', label: '', ping: true }])}><Plus /> {t('Add a person')}</Button>
      </div>
      <div className="space-y-1.5">
        <p className="text-[13px] font-semibold">{t('Chats')}</p>
        {draft.chats.map((chat, i) => (
          <div key={i} className="flex flex-wrap items-center gap-2">
            <Input className="w-48" value={chat.id} disabled={busy} placeholder={t('Chat id')} aria-label={t('Chat id')} onChange={(e) => setChats(replaceAt(draft.chats, i, { id: e.target.value }))} />
            <Input className="w-40" value={chat.label} disabled={busy} placeholder={t('Name')} aria-label={t('Name')} onChange={(e) => setChats(replaceAt(draft.chats, i, { label: e.target.value }))} />
            <Button size="sm" variant="ghost" disabled={busy} aria-label={t('Remove')} onClick={() => setChats(draft.chats.filter((_, at) => at !== i))}><X /></Button>
          </div>
        ))}
        <Button size="sm" disabled={busy} onClick={() => setChats([...draft.chats, { id: '', label: '' }])}><Plus /> {t('Add a chat')}</Button>
        <p className="text-xs text-ink-3">{t('Everyone in an allowed group sees the answers, whether or not they are on your list. Use a private chat with the bot for private answers.')}</p>
      </div>
      <Button size="sm" variant="primary" disabled={busy || !changed} onClick={() => void onSave(cleanAccess(draft))}>{t('Save access')}</Button>
    </div>
  );
}

/** What the plugin asks for, such as a bot token. A saved value never reaches this page. */
function ConfigForm({ plugin, disabled, onSave }: Readonly<{ plugin: InstalledIntegration; disabled: boolean; onSave(values: Record<string, string>): Promise<boolean> }>) {
  const [draft, setDraft] = useState<Record<string, string>>({});
  const values = typedValues(draft, plugin.configFields);
  const save = async () => {
    if (await onSave(values)) setDraft({});
  };
  if (!plugin.configFields.length) return null;
  return (
    <div className="flex flex-wrap items-end gap-3" data-testid="integration-config">
      {plugin.configFields.map((field) => (
        <Field key={field.name} label={field.label} className="min-w-60 flex-1">
          <Input
            type={field.secret ? 'password' : 'text'}
            autoComplete="off"
            aria-label={field.label}
            value={draft[field.name] ?? ''}
            placeholder={plugin.configured.includes(field.name) ? t('Saved') : ''}
            disabled={disabled}
            onChange={(e) => setDraft({ ...draft, [field.name]: e.target.value })}
          />
        </Field>
      ))}
      <Button size="sm" variant="primary" disabled={disabled || !Object.keys(values).length} onClick={() => void save()}>{t('Save')}</Button>
    </div>
  );
}

interface ViewProps {
  list: IntegrationList;
  busy: boolean;
  onEnable(id: string, enabled: boolean): void;
  onRetry(id: string): void;
  onRemove(plugin: InstalledIntegration): void;
  onConfigure(plugin: InstalledIntegration, values: Record<string, string>): Promise<boolean>;
  onAccess(id: string, access: IntegrationAccess): Promise<boolean>;
}

/** The list, with no requests of its own. */
export function IntegrationsView({ list, busy, onEnable, onRetry, onRemove, onConfigure, onAccess }: Readonly<ViewProps>) {
  if (!list.installed.length) return <p className="border-t border-line px-5 py-3 text-xs text-ink-3">{t('No integration plugins are installed.')}</p>;
  return (
    <div data-testid="integrations">
      {list.installed.map((plugin) => {
        const connection = plugin.connection && CONNECTION[plugin.connection.state];
        const canRetry = plugin.state === 'crashed' || plugin.state === 'invalid' || plugin.connection?.state === 'refused';
        return (
          <div key={plugin.id} className="space-y-3 border-t border-line px-5 py-3" data-testid="integration-row">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-semibold">{plugin.name}</span>
              <span className="num text-xs text-ink-3">{plugin.version}</span>
              {plugin.official ? <Badge tone="up">{t('Official')}</Badge> : <Badge tone="warn">{t('Third party')}</Badge>}
              <Badge tone={STATE[plugin.state].tone}>{t(STATE[plugin.state].text)}</Badge>
              {connection && <Badge tone={connection.tone}>{t(connection.text)}</Badge>}
              <span className="ml-auto flex items-center gap-2">
                <label className="flex items-center gap-1.5 text-xs text-ink-2">
                  <input type="checkbox" className="accent-[var(--accent)]" checked={plugin.enabled} disabled={busy} onChange={(e) => onEnable(plugin.id, e.target.checked)} />
                  {t('On')}
                </label>
                {canRetry && <Button size="sm" disabled={busy} onClick={() => onRetry(plugin.id)}><RotateCcw /> {t('Retry')}</Button>}
                <Button size="sm" variant="ghost" disabled={busy} onClick={() => onRemove(plugin)}><Trash2 /> {t('Remove')}</Button>
              </span>
            </div>
            {plugin.problem && <p className="text-xs text-down" data-testid="plugin-problem">{plugin.problem}</p>}
            {plugin.connection?.reason && <p className={`text-xs ${plugin.connection.state === 'refused' ? 'text-down' : 'text-ink-2'}`} data-testid="connection-reason">{plugin.connection.reason}</p>}
            {plugin.state === 'locked' && <p className="text-xs text-warn">{t('Unlock your master password to start this plugin or change its settings.')}</p>}
            {plugin.state === 'needs_config' && <p className="text-xs text-warn">{t('Fill in its settings below to start it.')}</p>}
            <div className="space-y-0.5 text-xs text-ink-2">
              <div>{t('Allowed to: {permissions}', { permissions: plugin.scopes.length ? plugin.scopes.map(scopeText).join(', ') : t('nothing') })}</div>
              <div>{t('Says it connects to: {domains}', { domains: plugin.domains.length ? plugin.domains.join(', ') : t('no sites') })}</div>
            </div>
            {!plugin.official && <PluginKey plugin={plugin} />}
            {/* A token typed for one publisher is never left standing in another's form. */}
            <ConfigForm key={plugin.publisherKey} plugin={plugin} disabled={busy || list.locked} onSave={(values) => onConfigure(plugin, values)} />
            {/* Starts again from what was saved, and from nothing else: a reload keeps what is being typed. */}
            <AccessEditor key={JSON.stringify(plugin.access)} access={plugin.access} busy={busy} onSave={(access) => onAccess(plugin.id, access)} />
          </div>
        );
      })}
    </div>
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
          {pending.official ? <Badge tone="up">{t('Official')}</Badge> : <Badge tone="warn">{t('Third party')}</Badge>}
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

export function IntegrationsCard() {
  const toast = useApp((s) => s.toast);
  const { data: list, error, reload } = useQuery(() => api.get<IntegrationList>('/integrations'), [], ['integrations', 'vault']);
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState<PendingIntegration | null>(null);
  const [phrase, setPhrase] = useState('');
  const [removing, setRemoving] = useState<InstalledIntegration | null>(null);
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
  const at = (id: string, what: string) => `/integrations/${encodeURIComponent(id)}${what}`;

  const retry = async (id: string) => {
    if (await run(() => api.post(at(id, '/retry')))) toast('info', t('Plugin restarted.'));
  };
  const configure = async ({ id, publisherKey }: InstalledIntegration, values: Record<string, string>) => {
    const saved = await run(() => api.put(at(id, '/config'), { publisherKey, values }));
    if (saved) toast('info', t('Settings saved.'));
    return saved;
  };
  const saveAccess = async (id: string, access: IntegrationAccess) => {
    const saved = await run(() => api.put(at(id, '/access'), access));
    if (saved) toast('info', t('Settings saved.'));
    return saved;
  };
  const remove = async () => {
    if (!removing) return;
    if (await run(() => api.del(at(removing.id, '')))) {
      setRemoving(null);
      toast('info', t('Plugin removed.'));
    }
  };

  const choose = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;
    if (file.size > MAX_PACKAGE_BYTES) {
      toast('error', t('That file is larger than the 64 MiB a plugin package can be.'));
      return;
    }
    setBusy(true);
    const result = await attempt(() => api.upload<IntegrationUpload>('/integrations/upload', file));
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

  return (
    <Card>
      <CardHeader
        title={t('Integrations')}
        description={t('Plugins that connect MochiPrep to a chat platform and post your notifications there. Each runs as a separate program. Choose what goes where in Settings > Notifications.')}
        action={
          <>
            <input ref={picker} type="file" accept=".mochiplugin" className="hidden" aria-label={t('Integration package')} onChange={choose} />
            <Button disabled={busy} onClick={() => picker.current?.click()}><Upload /> {t('Upload plugin')}</Button>
          </>
        }
      />
      {error && <p className="border-t border-line px-5 py-3 text-xs text-down">{error}</p>}
      {list && (
        <IntegrationsView
          list={list}
          busy={busy}
          onEnable={(id, enabled) => void run(() => api.put(at(id, '/enabled'), { enabled }))}
          onRetry={retry}
          onRemove={setRemoving}
          onConfigure={configure}
          onAccess={saveAccess}
        />
      )}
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
