import { ArrowLeft, Plus, RotateCcw, Trash2, X } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import type { InstalledIntegration, IntegrationAccess, IntegrationConfigField } from '@mochiprep/shared';
import { currentLocale, msg, t } from '@/lib/i18n';
import { PluginKey, STATE_LABEL } from './ExchangesCard';
import { Badge, Button, Field, Input, Select, type Tone } from './ui';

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
export const scopeText = (scope: string) => (Object.hasOwn(SCOPE, scope) ? t(SCOPE[scope]!) : scope);

/** What the owner can open to everyone in an allowed chat, in the backend's order: only commands that read. */
const OPENABLE: [string, string][] = [
  ['chart', msg('Market chart')],
  ['chart_account', msg("Charts with an account's trades")],
  ['status', msg('Status')],
  ['positions', msg('Positions')],
  ['agents', msg('Agents')],
  ['agent', msg("An agent's card")],
  ['signals', msg('Suggestions')],
  ['trades', msg('Recent trades')],
];

/** The list as it is saved: trimmed, without rows left wholly empty. One with a name but no id stays, so the backend says what is missing. */
export function cleanAccess(access: IntegrationAccess): IntegrationAccess {
  const trimmed = <T extends { id: string; label: string }>(rows: T[]) =>
    rows.map((row) => ({ ...row, id: row.id.trim(), label: row.label.trim() })).filter((row) => row.id || row.label);
  const open = OPENABLE.map(([name]) => name).filter((name) => access.open.includes(name));
  return { users: trimmed(access.users), chats: trimmed(access.chats), open };
}

const replaceAt = <T,>(rows: T[], at: number, change: Partial<T>) => rows.map((row, i) => (i === at ? { ...row, ...change } : row));

/** Whom the plugin may serve, and where. */
export function AccessEditor({ access, busy, help, chatsHelp, onSave }: Readonly<{ access: IntegrationAccess; busy: boolean; help?: ReactNode; chatsHelp?: ReactNode; onSave(access: IntegrationAccess): Promise<boolean> }>) {
  const [draft, setDraft] = useState(access);
  const changed = JSON.stringify(cleanAccess(draft)) !== JSON.stringify(access);
  const setUsers = (users: IntegrationAccess['users']) => setDraft({ ...draft, users });
  const setChats = (chats: IntegrationAccess['chats']) => setDraft({ ...draft, chats });
  const setOpen = (name: string, on: boolean) => setDraft({ ...draft, open: on ? [...draft.open, name] : draft.open.filter((open) => open !== name) });
  return (
    <div className="space-y-3" data-testid="integration-access">
      <div className="space-y-1.5">
        <p className="text-[13px] font-semibold">{t('People')}</p>
        {help}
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
        {chatsHelp}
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
      <div className="space-y-1.5">
        <p className="text-[13px] font-semibold">{t('Who else can use what')}</p>
        <p className="text-xs text-ink-3">{t('Anyone in an allowed group or channel can use these. Commands that trade or talk to agents always need the list.')}</p>
        <div className="flex flex-wrap gap-x-4 gap-y-1.5">
          {OPENABLE.map(([name, label]) => (
            <label key={name} className="flex items-center gap-1.5 text-xs text-ink-2">
              <input type="checkbox" className="accent-[var(--accent)]" aria-label={t(label)} checked={draft.open.includes(name)} disabled={busy} onChange={(e) => setOpen(name, e.target.checked)} />
              {t(label)}
            </label>
          ))}
        </div>
      </div>
      <Button size="sm" variant="primary" disabled={busy || !changed} onClick={() => void onSave(cleanAccess(draft))}>{t('Save access')}</Button>
    </div>
  );
}

const DISCORD_GUIDE = 'https://github.com/rinnyanneko/MochiPrep/blob/main/docs/DISCORD.md';

/** Where the ids come from, in MochiPrep's own words: a plugin cannot put text here. */
function DiscordHelp() {
  return (
    <p className="max-w-xl text-xs text-ink-3" data-testid="discord-help">
      {t('In Discord, turn on Developer Mode in User Settings > Advanced. Then right-click your name > Copy User ID, or a channel > Copy Channel ID.')}{' '}
      <a className="text-accent underline" href={DISCORD_GUIDE} target="_blank" rel="noreferrer">{t('Step-by-step guide')}</a>
    </p>
  );
}

const TELEGRAM_GUIDE = 'https://github.com/rinnyanneko/MochiPrep/blob/main/docs/TELEGRAM.md';

/** Telegram shows no ids, so the bot names them: whoever writes to it, and a group it is used in. */
function TelegramHelp() {
  return (
    <p className="max-w-xl text-xs text-ink-3" data-testid="telegram-help">
      {t('Write to your bot in a private chat. You will appear in the plugin\'s status with your id; add it here.')}{' '}
      <a className="text-accent underline" href={TELEGRAM_GUIDE} target="_blank" rel="noreferrer">{t('Step-by-step guide')}</a>
    </p>
  );
}

function TelegramChatsHelp() {
  return <p className="max-w-xl text-xs text-ink-3">{t('A group\'s id starts with -. Send any command there and the bot tells you the id privately.')}</p>;
}

/** The help an official plugin's access list gets, for the people and for the chats. */
function accessHelp(plugin: Readonly<{ id: string; official: boolean }>): { help?: ReactNode; chatsHelp?: ReactNode } {
  if (!plugin.official) return {};
  if (plugin.id === 'discord') return { help: <DiscordHelp /> };
  if (plugin.id === 'telegram') return { help: <TelegramHelp />, chatsHelp: <TelegramChatsHelp /> };
  return {};
}

const INVITE = /(https:\/\/discord\.com\/oauth2\/authorize\?[\w=&+.%-]+)/;

/** A plugin's own words, as plain text but for an address that adds a bot to a Discord server. */
function Reason({ text }: Readonly<{ text: string }>) {
  const [before, address, ...after] = text.split(INVITE);
  if (!address) return text;
  return <>{before}<a className="break-all text-accent underline" href={address} target="_blank" rel="noreferrer">{address}</a>{after.join('')}</>;
}

/** A text of the plugin's in the language in use, or as the plugin wrote it. Always shown as plain text. */
function pluginText({ translations }: InstalledIntegration, text: string): string {
  const texts = translations[currentLocale()];
  return texts && Object.hasOwn(texts, text) ? texts[text]! : text;
}

/** What a field shows before the owner types: what is saved, or the default where an empty one would say nothing. */
const savedValue = ({ values }: InstalledIntegration, field: IntegrationConfigField): string =>
  (Object.hasOwn(values, field.name) ? values[field.name] : undefined) ?? (field.type === 'toggle' || field.type === 'select' ? (field.default ?? '') : '');

/** What was typed into a field, if anything. A plugin may name one `constructor`. */
const typed = (draft: Record<string, string>, name: string): string | undefined => (Object.hasOwn(draft, name) ? draft[name] : undefined);

/** The draft but for one field. */
export const without = (draft: Record<string, string>, name: string): Record<string, string> =>
  Object.fromEntries(Object.entries(draft).filter(([field]) => field !== name));

/** What to send: the fields that now differ. An empty secret keeps what is saved, which the page never sees. One an update dropped is left out. */
export function changedValues(draft: Record<string, string>, plugin: InstalledIntegration): Record<string, string> {
  // From entries, since assigning to `__proto__`, a name a plugin may use, adds no field.
  return Object.fromEntries(
    plugin.configFields.flatMap((field) => {
      const value = typed(draft, field.name)?.trim();
      return value !== undefined && value !== savedValue(plugin, field) ? [[field.name, value]] : [];
    }),
  );
}

interface SettingProps {
  plugin: InstalledIntegration;
  field: IntegrationConfigField;
  value: string;
  disabled: boolean;
  onChange(value: string): void;
  onClear(): void;
}

function Setting({ plugin, field, value, disabled, onChange, onClear }: Readonly<SettingProps>) {
  const label = pluginText(plugin, field.label);
  const help = field.help && pluginText(plugin, field.help);
  if (field.type === 'toggle') {
    return (
      <label className="block">
        <span className="flex items-center gap-2 text-[13px] text-ink">
          <input type="checkbox" className="accent-[var(--accent)]" aria-label={label} checked={value === 'true'} disabled={disabled} onChange={(e) => onChange(String(e.target.checked))} />
          {label}
        </span>
        {help && <span className="mt-1 block text-[11px] text-ink-3">{help}</span>}
      </label>
    );
  }
  if (field.type === 'select') {
    return (
      <Field label={label} hint={help}>
        <Select aria-label={label} value={value} disabled={disabled} onChange={(e) => onChange(e.target.value)}>
          {field.options?.map((option) => <option key={option.value} value={option.value}>{pluginText(plugin, option.label)}</option>)}
        </Select>
      </Field>
    );
  }
  const saved = field.secret && plugin.configured.includes(field.name);
  const numeric = field.type === 'number';
  return (
    <div className="flex items-start gap-2">
      <Field label={label} hint={help} className="min-w-0 flex-1">
        <Input
          type={field.secret ? 'password' : 'text'}
          // Phones show no minus sign on the number pad.
          inputMode={numeric && (field.min ?? -1) >= 0 ? 'numeric' : undefined}
          autoComplete="off"
          aria-label={label}
          value={value}
          placeholder={saved ? t('Saved') : (field.default ?? '')}
          disabled={disabled}
          onChange={(e) => onChange(e.target.value)}
        />
      </Field>
      {saved && field.optional && (
        <Button size="sm" variant="ghost" className="mt-5" disabled={disabled} aria-label={t('Clear {name}', { name: label })} onClick={onClear}><X /></Button>
      )}
    </div>
  );
}

/** The plugin's own settings. Everything it says about them stays inside this part of the page. */
function PluginSettings({ plugin, disabled, onSave }: Readonly<{ plugin: InstalledIntegration; disabled: boolean; onSave(values: Record<string, string>): Promise<boolean> }>) {
  const [draft, setDraft] = useState<Record<string, string>>({});
  const changed = changedValues(draft, plugin);
  const save = async () => {
    if (await onSave(changed)) setDraft({});
  };
  const clear = async (name: string) => {
    if (await onSave({ [name]: '' })) setDraft((now) => without(now, name));
  };
  if (!plugin.configFields.length) return null;
  return (
    <section data-testid="integration-config">
      <h3 className="text-[13px] font-semibold">{t('Plugin settings')}</h3>
      {!plugin.official && (
        <p className="mt-1 text-xs text-warn">{t('These questions are from the publisher of this plugin, not from MochiPrep. Never enter your MochiPrep master password or an exchange key here.')}</p>
      )}
      <div className="mt-3 max-w-xl space-y-3">
        {plugin.configFields.map((field) => (
          <div key={field.name} className="space-y-3">
            {field.section && <h4 className="border-t border-line pt-3 text-xs font-semibold text-ink-2">{pluginText(plugin, field.section)}</h4>}
            <Setting
              plugin={plugin}
              field={field}
              value={typed(draft, field.name) ?? savedValue(plugin, field)}
              disabled={disabled}
              onChange={(value) => setDraft({ ...draft, [field.name]: value })}
              onClear={() => void clear(field.name)}
            />
          </div>
        ))}
        <Button size="sm" variant="primary" disabled={disabled || !Object.keys(changed).length} onClick={() => void save()}>{t('Save')}</Button>
      </div>
    </section>
  );
}

/** Its state, as badges. */
export function IntegrationBadges({ plugin }: Readonly<{ plugin: InstalledIntegration }>) {
  const connection = plugin.connection && CONNECTION[plugin.connection.state];
  return (
    <>
      <span className="num text-xs text-ink-3">{plugin.version}</span>
      {plugin.official ? <Badge tone="up">{t('Official')}</Badge> : <Badge tone="warn">{t('Third party')}</Badge>}
      <Badge tone={STATE[plugin.state].tone}>{t(STATE[plugin.state].text)}</Badge>
      {connection && <Badge tone={connection.tone}>{t(connection.text)}</Badge>}
    </>
  );
}

/** What stops it from working, if anything. */
export function IntegrationTrouble({ plugin }: Readonly<{ plugin: InstalledIntegration }>) {
  return (
    <>
      {plugin.problem && <p className="text-xs text-down" data-testid="plugin-problem">{plugin.problem}</p>}
      {plugin.connection?.reason && <p className={`text-xs ${plugin.connection.state === 'refused' ? 'text-down' : 'text-ink-2'}`} data-testid="connection-reason"><Reason text={plugin.connection.reason} /></p>}
      {plugin.state === 'locked' && <p className="text-xs text-warn">{t('Unlock your master password to start this plugin or change its settings.')}</p>}
      {plugin.state === 'needs_config' && <p className="text-xs text-warn">{t('Fill in its settings to start it.')}</p>}
    </>
  );
}

/** What the pages can ask of the backend. */
export interface IntegrationActions {
  onEnable(id: string, enabled: boolean): void;
  onRetry(id: string): void;
  onRemove(plugin: InstalledIntegration): void;
  onConfigure(plugin: InstalledIntegration, values: Record<string, string>): Promise<boolean>;
  onAccess(plugin: InstalledIntegration, access: IntegrationAccess): Promise<boolean>;
}

interface PageProps extends IntegrationActions {
  plugin: InstalledIntegration;
  locked: boolean;
  busy: boolean;
  hidden: boolean;
  onBack(): void;
}

/** One plugin's settings page. MochiPrep draws all of it: a plugin only declares its questions. */
export function IntegrationPage({ plugin, locked, busy, hidden, onBack, onEnable, onRetry, onRemove, onConfigure, onAccess }: Readonly<PageProps>) {
  const canRetry = plugin.state === 'crashed' || plugin.state === 'invalid' || plugin.connection?.state === 'refused';
  return (
    <div hidden={hidden} data-testid="integration-page">
      <div className="space-y-2 px-5 py-3">
        <Button size="sm" variant="ghost" className="-ml-2" onClick={onBack}><ArrowLeft /> {t('All integrations')}</Button>
        <div className="flex flex-wrap items-center gap-2">
          <h2 className="text-[15px] font-semibold">{plugin.name}</h2>
          <IntegrationBadges plugin={plugin} />
          <span className="ml-auto flex items-center gap-2">
            <label className="flex items-center gap-1.5 text-xs text-ink-2">
              <input type="checkbox" className="accent-[var(--accent)]" checked={plugin.enabled} disabled={busy} onChange={(e) => onEnable(plugin.id, e.target.checked)} />
              {t('On')}
            </label>
            {canRetry && <Button size="sm" disabled={busy} onClick={() => onRetry(plugin.id)}><RotateCcw /> {t('Retry')}</Button>}
          </span>
        </div>
        <IntegrationTrouble plugin={plugin} />
      </div>
      {plugin.configFields.length > 0 && (
        <div className="border-t border-line px-5 py-4">
          {/* A token typed for one publisher is never left standing in another's form. */}
          <PluginSettings key={plugin.publisherKey} plugin={plugin} disabled={busy || locked} onSave={(values) => onConfigure(plugin, values)} />
        </div>
      )}
      <div className="border-t border-line px-5 py-4">
        {/* Starts again from what was saved, or for another publisher's plugin, and from nothing else: a reload keeps what is being typed. */}
        <AccessEditor key={JSON.stringify([plugin.publisherKey, plugin.access])} access={plugin.access} busy={busy} {...accessHelp(plugin)} onSave={(access) => onAccess(plugin, access)} />
      </div>
      <div className="space-y-2 border-t border-line px-5 py-4 text-xs text-ink-2">
        <div>{t('Allowed to: {permissions}', { permissions: plugin.scopes.length ? plugin.scopes.map(scopeText).join(', ') : t('nothing') })}</div>
        <div>{t('Says it connects to: {domains}', { domains: plugin.domains.length ? plugin.domains.join(', ') : t('no sites') })}</div>
        {!plugin.official && <PluginKey plugin={plugin} />}
        <Button size="sm" variant="danger" disabled={busy} onClick={() => onRemove(plugin)}><Trash2 /> {t('Remove plugin')}</Button>
      </div>
    </div>
  );
}
