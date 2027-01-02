import { Download, RotateCcw, ShieldAlert, Trash2, TriangleAlert, Upload } from 'lucide-react';
import { useRef, useState, type ChangeEvent } from 'react';
import {
  pluginTrustPhrase,
  type ExchangePluginList,
  type ExchangePluginUpload,
  type InstalledExchangePlugin,
  type PendingExchangePlugin,
} from '@mochiprep/shared';
import { api } from '@/lib/api';
import { attempt, useApp, useQuery } from '@/store';
import { Badge, Button, Card, CardHeader, Dialog, Field, Input, type Tone } from './ui';
import { msg, t } from '@/lib/i18n';

/** Shown before the phrase input: a third-party plugin sees the key and is outside the risk checks. */
export const THIRD_PARTY_WARNING = msg(
  "This plugin is not made by MochiPrep. It receives your API key for this exchange and can place any order with it, and it could misreport positions or key permissions. MochiPrep's risk checks only cover orders placed through MochiPrep, and MochiPrep cannot limit which sites it connects to. Only use plugins you trust, with a sub-account that cannot withdraw and holds limited funds.",
);

/** What removing a plugin does to its accounts, and when their saved keys reconnect. */
export const removeWarningText = (name: string): string =>
  t('Removing the {name} plugin disarms and disconnects every {name} account. Saved keys stay: when a plugin is installed again while MochiPrep is unlocked, the accounts with saved keys reconnect at once, with real-money accounts disarmed; while locked, they reconnect at the next unlock. Positions on {name} cannot be closed through MochiPrep meanwhile.', { name });

/** What updating a plugin does to its accounts: the same steps as a removal and an install. */
export const updateWarningText = (name: string): string =>
  t('Installing it disarms and disconnects every {name} account. Accounts with saved keys reconnect at once while MochiPrep is unlocked, else at the next unlock. Real-money accounts stay disarmed until you arm them again. Orders already on {name} stay there.', { name });

/** The button that installs `update` in place of the installed plugin. */
const updateLabel = (update: NonNullable<InstalledExchangePlugin['update']>): string =>
  update.reinstall ? t('Install version {version}', { version: update.version }) : t('Update to {version}', { version: update.version });

/** The card's description. */
export const EXCHANGES_DESCRIPTION = msg(
  'Each exchange runs as a separate plugin program. MochiPrep makes and signs the OKX, Bybit and Binance plugins; the exchanges do not. The OKX plugin installs automatically on upgrade when you have OKX accounts; otherwise press Install.',
);

/** Who made a plugin: beside a company's name, "official" reads as that company's own. */
export function MakerBadge({ official }: Readonly<{ official: boolean }>) {
  return official ? <Badge tone="up">{t('By MochiPrep')}</Badge> : <Badge tone="warn">{t('Third party')}</Badge>;
}

export const NOT_AFFILIATED = msg('MochiPrep is not affiliated with OKX, Bybit, Binance, Discord or Telegram.');

export const missingPluginPositionsText = (name: string): string =>
  t('Positions on {name} cannot be closed through MochiPrep until the plugin is installed. Stop-loss and take-profit orders already on {name} still work. Close positions on the {name} website if needed.', { name });

/** The limit the server enforces on an upload. */
export const MAX_PACKAGE_BYTES = 64 * 1024 * 1024;

export const STATE_LABEL: Record<InstalledExchangePlugin['state'], { text: string; tone: Tone }> = {
  running: { text: msg('Running'), tone: 'up' },
  starting: { text: msg('Starting'), tone: 'info' },
  stopped: { text: msg('Stopped'), tone: 'neutral' },
  crashed: { text: msg('Crashed'), tone: 'down' },
  invalid: { text: msg('Invalid'), tone: 'down' },
};

/** What an exchange row says while its plugin is not installed. `hasPositions` adds what that means for open positions: set on an account's row, whose positions cannot be read without the plugin. */
export function MissingPluginNotice({ name, hasPositions }: Readonly<{ name: string; hasPositions: boolean }>) {
  return (
    <div className="w-full space-y-1 rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn" data-testid="needs-plugin">
      <p className="font-semibold">{t('Needs the {name} plugin. Install it in Settings > Exchanges.', { name })}</p>
      {hasPositions && <p data-testid="needs-plugin-positions">{missingPluginPositionsText(name)}</p>}
    </div>
  );
}

export function PluginKey({ plugin }: Readonly<{ plugin: { keyId: string; publisherKey: string } }>) {
  // Both lines: a key id is chosen by the publisher, so only the whole key identifies it.
  return (
    <div className="w-full space-y-0.5 text-[11px] text-ink-3" data-testid="plugin-key">
      <div>{t('Key id')} <code className="num text-ink-2">{plugin.keyId}</code></div>
      <div className="break-all">{t('Publisher key')} <code className="num text-ink-2">{plugin.publisherKey}</code></div>
    </div>
  );
}

interface ViewProps {
  list: ExchangePluginList;
  busy: boolean;
  onInstall(id: string): void;
  onUpdate(plugin: InstalledExchangePlugin): void;
  onRetry(id: string): void;
  onRemove(plugin: InstalledExchangePlugin): void;
}

/** The lists, with no requests of its own. */
export function ExchangesView({ list, busy, onInstall, onUpdate, onRetry, onRemove }: Readonly<ViewProps>) {
  const known = new Set([...list.installed.map((p) => p.id), ...list.needed.map((p) => p.id)]);
  const offered = list.catalog.available.filter((entry) => !known.has(entry.id));
  return (
    <div data-testid="exchange-plugins">
      {list.installed.map((plugin) => {
        const state = STATE_LABEL[plugin.state];
        return (
          <div key={plugin.id} className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3" data-testid="plugin-row">
            <span className="font-semibold">{plugin.name}</span>
            <span className="num text-xs text-ink-3">{plugin.version}</span>
            <MakerBadge official={plugin.official} />
            <Badge tone={state.tone}>{t(state.text)}</Badge>
            <span className="ml-auto flex gap-1">
              {plugin.update && (
                <Button size="sm" variant="primary" disabled={busy} onClick={() => onUpdate(plugin)}><Download /> {updateLabel(plugin.update)}</Button>
              )}
              {(plugin.state === 'crashed' || plugin.state === 'invalid') && (
                <Button size="sm" disabled={busy} onClick={() => onRetry(plugin.id)}><RotateCcw /> {t('Retry')}</Button>
              )}
              <Button size="sm" variant="ghost" disabled={busy} onClick={() => onRemove(plugin)}><Trash2 /> {t('Remove')}</Button>
            </span>
            {plugin.problem && <p className="w-full text-xs text-down" data-testid="plugin-problem">{plugin.problem}</p>}
            {!plugin.official && <PluginKey plugin={plugin} />}
          </div>
        );
      })}
      {list.needed.map((plugin) => (
        <div key={plugin.id} className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3" data-testid="plugin-needed">
          <span className="font-semibold">{plugin.name}</span>
          <Badge tone="warn">{t('Not installed')}</Badge>
          <span className="ml-auto">
            <Button size="sm" variant="primary" disabled={busy} onClick={() => onInstall(plugin.id)}><Download /> {t('Install')}</Button>
          </span>
          {plugin.problem && <p className="w-full text-xs text-down" data-testid="plugin-problem">{plugin.problem}</p>}
        </div>
      ))}
      {offered.map((entry) => (
        <div key={entry.id} className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3" data-testid="plugin-offered">
          <span className="font-semibold">{entry.name}</span>
          <span className="num text-xs text-ink-3">{entry.version}</span>
          <MakerBadge official />
          <span className="ml-auto">
            <Button size="sm" variant="primary" disabled={busy} onClick={() => onInstall(entry.id)}><Download /> {t('Install')}</Button>
          </span>
        </div>
      ))}
      {list.catalog.error && <p className="border-t border-line px-5 py-3 text-xs text-warn" data-testid="catalog-error">{list.catalog.error}</p>}
      {!list.installed.length && !list.needed.length && !offered.length && !list.catalog.error && (
        <p className="border-t border-line px-5 py-3 text-xs text-ink-3">{t('No exchange plugins are installed.')}</p>
      )}
    </div>
  );
}

interface ApprovalProps {
  pending: PendingExchangePlugin;
  phrase: string;
  busy: boolean;
  onPhrase(value: string): void;
  onApprove(): void;
  onCancel(): void;
}

/** The approval step for a plugin signed by a key the owner has not trusted. Approve needs the exact phrase. */
export function ApprovalForm({ pending, phrase, busy, onPhrase, onApprove, onCancel }: Readonly<ApprovalProps>) {
  const expected = pluginTrustPhrase(pending.keyId);
  return (
    <>
      <p className="mb-3 flex items-start gap-2 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down" data-testid="third-party-warning">
        <TriangleAlert className="mt-0.5 size-4 shrink-0" />
        {t(THIRD_PARTY_WARNING)}
      </p>
      <div className="mb-3 space-y-1 text-[13px] text-ink-2">
        <div><span className="font-semibold">{pending.name}</span> <span className="num text-ink-3">{pending.version}</span></div>
        <PluginKey plugin={pending} />
        <div data-testid="plugin-domains">{t('Says it connects to: {domains}', { domains: pending.domains.length ? pending.domains.join(', ') : t('no sites') })}</div>
        <p className="text-[11px] text-ink-3">{t('A key id is chosen by whoever made the key. Compare the whole publisher key with the one the publisher gave you.')}</p>
      </div>
      <Field label={t('Type {phrase} to confirm', { phrase: expected })}>
        <Input autoComplete="off" value={phrase} onChange={(e) => onPhrase(e.target.value)} aria-label={t('Plugin approval phrase')} />
      </Field>
      <div className="mt-4 flex justify-end gap-2">
        <Button disabled={busy} onClick={onCancel}>{t('Cancel')}</Button>
        <Button variant="danger" disabled={busy || phrase !== expected} onClick={onApprove}><ShieldAlert /> {t('Approve plugin')}</Button>
      </div>
    </>
  );
}

export function RemoveForm({ plugin, busy, onRemove, onCancel }: Readonly<{ plugin: InstalledExchangePlugin; busy: boolean; onRemove(): void; onCancel(): void }>) {
  return (
    <>
      <p className="text-[13px] text-ink-2" data-testid="remove-warning">
        {removeWarningText(plugin.name)}
      </p>
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onCancel}>{t('Cancel')}</Button>
        <Button variant="danger" disabled={busy} onClick={onRemove}><Trash2 /> {t('Remove plugin')}</Button>
      </div>
    </>
  );
}

export function UpdateForm({ plugin, busy, onUpdate, onCancel }: Readonly<{ plugin: InstalledExchangePlugin; busy: boolean; onUpdate(): void; onCancel(): void }>) {
  return (
    <>
      <p className="text-[13px] text-ink-2" data-testid="update-warning">{updateWarningText(plugin.name)}</p>
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onCancel}>{t('Cancel')}</Button>
        <Button variant="primary" disabled={busy || !plugin.update} onClick={onUpdate}><Download /> {plugin.update ? updateLabel(plugin.update) : t('Install')}</Button>
      </div>
    </>
  );
}

export function ExchangesCard() {
  const toast = useApp((s) => s.toast);
  const { data: list, error, reload } = useQuery(() => api.get<ExchangePluginList>('/exchange-plugins'), [], ['exchange']);
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState<PendingExchangePlugin | null>(null);
  const [phrase, setPhrase] = useState('');
  const [removing, setRemoving] = useState<InstalledExchangePlugin | null>(null);
  const [updating, setUpdating] = useState<InstalledExchangePlugin | null>(null);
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

  const install = async (id: string) => {
    if (await run(() => api.post('/exchange-plugins/install', { id }))) toast('info', t('Plugin installed.'));
  };
  const update = async () => {
    if (!updating) return;
    const { id, version: replaces, update: offer } = updating;
    const installed = await run(() => api.post('/exchange-plugins/install', { id, version: offer?.version, replaces }));
    // Closed after a failure too: the offer may have changed, so the owner agrees to the new one.
    setUpdating(null);
    if (installed) toast('info', t('Plugin installed.'));
  };
  const retry = async (id: string) => {
    if (await run(() => api.post(`/exchange-plugins/${encodeURIComponent(id)}/retry`))) toast('info', t('Plugin restarted.'));
  };
  const remove = async () => {
    if (!removing) return;
    const id = removing.id;
    if (await run(() => api.del(`/exchange-plugins/${encodeURIComponent(id)}`))) {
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
    const result = await attempt(() => api.upload<ExchangePluginUpload>('/exchange-plugins/upload', file));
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
    const token = pending.token;
    approving.current = true;
    const approved = await run(() => api.post('/exchange-plugins/approve', { token, confirmation: phrase }));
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
        title={t('Exchanges')}
        description={t(EXCHANGES_DESCRIPTION)}
        action={
          <>
            <input ref={picker} type="file" accept=".mochiplugin" className="hidden" aria-label={t('Plugin package')} onChange={choose} />
            <Button disabled={busy} onClick={() => picker.current?.click()}><Upload /> {t('Upload plugin')}</Button>
          </>
        }
      />
      {error && <p className="border-t border-line px-5 py-3 text-xs text-down" data-testid="plugins-error">{error}</p>}
      {list && <ExchangesView list={list} busy={busy} onInstall={install} onUpdate={setUpdating} onRetry={retry} onRemove={setRemoving} />}
      <p className="border-t border-line px-5 py-3 text-xs text-ink-3">{t(NOT_AFFILIATED)}</p>
      {pending && (
        <Dialog open onOpenChange={closePending} title={t('Trust {name}?', { name: pending.name })} description={t('This plugin is signed by a key you have not approved.')}>
          <ApprovalForm pending={pending} phrase={phrase} busy={busy} onPhrase={setPhrase} onApprove={approve} onCancel={closePending} />
        </Dialog>
      )}
      {updating && (
        <Dialog open onOpenChange={() => setUpdating(null)} title={t('Update {name}?', { name: updating.name })}>
          <UpdateForm plugin={updating} busy={busy} onUpdate={update} onCancel={() => setUpdating(null)} />
        </Dialog>
      )}
      {removing && (
        <Dialog open onOpenChange={() => setRemoving(null)} title={t('Remove {name}?', { name: removing.name })}>
          <RemoveForm plugin={removing} busy={busy} onRemove={remove} onCancel={() => setRemoving(null)} />
        </Dialog>
      )}
    </Card>
  );
}
