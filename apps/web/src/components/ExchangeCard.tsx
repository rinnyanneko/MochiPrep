import { Link2, ShieldAlert, ShieldOff, Tags, TriangleAlert, Unplug } from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import {
  ARM_PHRASE,
  DEFAULT_LIVE_LIMITS,
  type AccountVenue,
  type ExchangePluginConnect,
  type ExchangePluginList,
  type ExchangeStatus,
  type PaperAccount,
  type RiskSettings,
  type UnprotectedFill,
} from '@mochiprep/shared';
import { api } from '@/lib/api';
import { cancellable, type Cancellable } from '@/lib/cancellable';
import { groupAccounts } from '@/lib/accountGroups';

import { DYOR_NOTICE } from '@/lib/notices';
import { directionTerm } from '@/lib/terms';
import { exchangeIdOf, exchangeName, isLiveVenue } from '@/lib/venue';
import { attempt, useApp, useDateTime, useQuery } from '@/store';
import { MissingPluginNotice } from './ExchangesCard';
import { VenueBadge } from './trading';
import { Badge, Button, Card, CardHeader, Dialog, Field, Input, Select } from './ui';
import { msg, t } from '@/lib/i18n';

/** The server's text (`TRANSFER_WARNING` in runtime/exchange.rs, pinned by its `web_copied_texts_are_pinned`) for a key that can move funds out of the account. */
export const TRANSFER_WARNING = msg('This key can transfer funds out of this account. MochiPrep never transfers, but anyone holding the key could.');

/**
 * The server's text (`permissions_unverified_warning` in runtime/exchange.rs) for a Demo key whose
 * permissions the exchange could not report. Pinned to the same literal on both sides: Rust's
 * `web_copied_texts_are_pinned` and apps/web/test/binance-connect.test.tsx.
 */
export const permissionsUnverifiedWarning = (name: string): string =>
  t("{name} Demo cannot report this key's permissions. Demo funds are not real.", { name });

/** What the account row says about a fill left without its exchange-held stop. */
export const unprotectedFillWarning = (fill: UnprotectedFill): string =>
  t('{symbol} {side} has no working stop on the exchange yet. Close it or set a stop. {reason}', { symbol: fill.symbol, side: directionTerm(fill.side), reason: fill.reason });

/** An exchange the owner can connect: its id (the route segment), its name, and what its manifest says. */
export interface ConnectTarget {
  id: string;
  name: string;
  /** Signed with the official key, so its labels are ours to translate. */
  official?: boolean;
  connect?: ExchangePluginConnect;
}

/** OKX's credential inputs and request keys, as they always were. Its manifest is not read for them. */
const OKX_FIELDS = [
  { name: 'apiKey', label: msg('API key'), secret: true },
  { name: 'secretKey', label: msg('Secret key'), secret: true },
  { name: 'passphrase', label: msg('Passphrase'), secret: true },
];

/** The official plugins' manifests name these too. A third-party plugin's own labels show as it wrote them. */
export const MANIFEST_FIELD_LABELS = [msg('API Key'), msg('Secret Key')];

/** What the owner must set up on the exchange's side, shown with the environment choice. */
const SETUP_NOTES: Record<string, string> = {
  okx: msg('Try Demo Trading first: it needs a key created in OKX demo mode.'),
  bybit: msg('Use a Unified Trading Account with Isolated Margin and one-way mode. Demo Trading needs a key created in Bybit Demo Trading.'),
  binance: msg('Use one-way mode, Single-Asset Mode and isolated margin. Create an HMAC API key with Futures enabled and Withdrawals off. Binance cannot hold a stop on an order before it fills, so each new position is briefly unprotected until MochiPrep places its stop.'),
};

/** Every installed exchange that can be connected, OKX first; before the list loads, OKX alone. */
export function connectTargets(plugins: ExchangePluginList | null): ConnectTarget[] {
  if (!plugins) return [{ id: 'okx', name: 'OKX' }];
  return plugins.installed
    // Another exchange without its connect info cannot be offered: its fields come from there.
    .filter((p) => p.state !== 'invalid' && (p.id === 'okx' || p.connect))
    .map((p) => ({ id: p.id, name: p.name, official: p.official, connect: p.connect }))
    .sort((a, b) => Number(b.id === 'okx') - Number(a.id === 'okx'));
}

/**
 * The target a Reconnect of this account opens. Null when the account's exchange is not OKX and
 * its manifest is not known (the plugin list is loading, or the plugin is invalid): the dialog
 * would have no right inputs, so none opens.
 */
export function reconnectTarget(status: ExchangeStatus, targets: ConnectTarget[]): ConnectTarget | null {
  const id = exchangeIdOf(status.venue) ?? 'okx';
  const found = targets.find((t) => t.id === id);
  if (found) return found;
  return id === 'okx' ? { id, name: exchangeName(id) } : null;
}

const venueOf = (target: ConnectTarget, environment: 'demo' | 'live'): AccountVenue =>
  `${target.id.toUpperCase()}_${environment === 'live' ? 'LIVE' : 'DEMO'}` as AccountVenue;

/** The environments and credential inputs the dialog offers: from the manifest, except OKX's fixed ones. */
function connectShape(target: ConnectTarget) {
  const okx = target.id === 'okx';
  return {
    // Never OKX's inputs for another exchange: without its manifest it has none, and no dialog opens.
    fields: okx ? OKX_FIELDS : (target.connect?.credentialFields ?? []),
    environments: target.connect?.environments ?? (['demo', 'live'] as const),
    okx,
  };
}

/**
 * Sends a connect. OKX keeps the request it always sent; the others post the generic body with
 * `fields`. A reconnect names its account, so the server refuses the key of any other one.
 */
export function postConnect(
  target: ConnectTarget,
  input: { name: string; venue: AccountVenue; values: Record<string, string>; limits: RiskSettings; remember: boolean; accountId?: string },
) {
  const { name, venue, values, limits, remember, accountId } = input;
  const body = {
    name,
    environment: venue,
    ...(target.id === 'okx' ? values : { fields: values }),
    limits,
    remember,
    ...(accountId && { accountId }),
  };
  return api.post<{ warnings?: string[] }>(`/exchange/${target.id}/connect`, body);
}

/** The dialog's inputs and texts, without the dialog around them. */
export function ConnectForm({ target, preset, onClose }: { target: ConnectTarget; preset: ExchangeStatus | null; onClose(): void }) {
  const { fields, environments, okx } = connectShape(target);
  const [environment, setEnvironment] = useState<'demo' | 'live'>(preset && isLiveVenue(preset.venue) ? 'live' : 'demo');
  const [name, setName] = useState(preset?.name ?? '');
  const [values, setValues] = useState<Record<string, string>>({});
  const [limits, setLimits] = useState<RiskSettings>(preset?.limits ?? DEFAULT_LIVE_LIMITS);
  const [busy, setBusy] = useState(false);
  const toast = useApp((s) => s.toast);
  const unlocked = useApp((s) => s.vault === 'UNLOCKED');
  const [remember, setRemember] = useState(preset?.saved ?? false);
  const venue = venueOf(target, environment);

  const connect = async () => {
    setBusy(true);
    const answer = await attempt(() => postConnect(target, { name, venue, values, limits, remember: remember && unlocked, accountId: preset?.accountId }));
    setBusy(false);
    if (answer) {
      toast('info', t('Connected to {name}.', { name: target.name }));
      for (const warning of answer.warnings ?? []) toast('warn', warning);
      onClose();
    }
  };

  const limit = (label: string, key: 'maxNotional' | 'maxLeverage' | 'maxDailyLossPct' | 'maxOpenPositions' | 'maxRiskPerTradePct', about?: { hint: string; className: string }) => (
    <Field label={label} {...about}>
      <Input type="number" min={0} step="any" value={limits[key]} onChange={(e) => setLimits({ ...limits, [key]: Number(e.target.value) })} />
    </Field>
  );

  return (
    <>
      <div className="grid gap-3 sm:grid-cols-2">
        <Field label={t('Environment')} hint={SETUP_NOTES[target.id] && t(SETUP_NOTES[target.id]!)}>
          <Select value={environment} disabled={!!preset} onChange={(e) => setEnvironment(e.target.value as 'demo' | 'live')}>
            {environments.includes('demo') && <option value="demo">{t('Demo Trading (virtual funds)')}</option>}
            {environments.includes('live') && <option value="live">{t('Live (REAL MONEY)')}</option>}
          </Select>
        </Field>
        <Field label={t('Account name')}><Input value={name} disabled={!!preset} onChange={(e) => setName(e.target.value)} placeholder={t('My {name}', { name: target.name })} /></Field>
        {fields.map((field, i) => (
          <Field key={field.name} label={okx || target.official ? t(field.label) : field.label} className={i === fields.length - 1 && fields.length % 2 === 1 ? 'sm:col-span-2' : undefined}>
            <Input
              type={field.secret ? 'password' : 'text'}
              autoComplete="off"
              value={values[field.name] ?? ''}
              onChange={(e) => setValues({ ...values, [field.name]: e.target.value })}
            />
          </Field>
        ))}
        <label className="flex items-start gap-2 text-xs text-ink-2 sm:col-span-2">
          <input type="checkbox" className="mt-0.5 accent-[var(--accent)]" disabled={!unlocked} checked={remember && unlocked} onChange={(e) => setRemember(e.target.checked)} />
          <span>
            {t('Save encrypted with my master password')}
            <span className="block text-[11px] text-ink-3">
              {unlocked
                ? t('Reconnects when you unlock after a restart. Real accounts still start disarmed. Disconnecting deletes the saved key.')
                : t('Set and unlock a master password in Settings to use this.')}
            </span>
          </span>
        </label>
      </div>
      <h3 className="mt-4 mb-2 text-sm font-semibold">{t('Account ceilings')}</h3>
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-3">
        {limit(t('Max per order (USDT)'), 'maxNotional')}
        {limit(t('Max leverage (x)'), 'maxLeverage')}
        {limit(t('Max daily loss (%)'), 'maxDailyLossPct')}
        {limit(t('Max positions'), 'maxOpenPositions')}
        {limit(t('Risk per trade (%)'), 'maxRiskPerTradePct', { hint: t('Agents only: how much of the equity a trade may lose at its stop loss. It decides how large their positions are.'), className: 'col-span-2' })}
      </div>
      <p className="mt-3 text-xs text-ink-3">
        {t('Enforced on every order from you or any agent. A stop loss is always required. The key must be Trade only: a key with withdrawal permission is refused.')}
        {okx && ` ${t('The OKX account must use one-way position mode.')}`}
      </p>
      {environment === 'live' && (
        <p className="mt-3 flex items-start gap-2 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down">
          <TriangleAlert className="mt-0.5 size-4 shrink-0" />
          {okx
            ? t("This connects real funds. MochiPrep's OKX integration is tested against a simulated exchange and has had only its developer's trial on a real account, so use small limits, and try Demo Trading first.")
            : t("This connects real funds. MochiPrep's {name} integration has only been tested against a simulated exchange, so use small limits, and try Demo Trading first.", { name: target.name })}
        </p>
      )}
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onClose}>{t('Cancel')}</Button>
        <Button variant="primary" disabled={busy || !name.trim() || fields.some((f) => !(values[f.name] ?? '').trim())} onClick={connect}>
          <Link2 /> {busy ? t('Verifying...') : t('Verify and connect')}
        </Button>
      </div>
    </>
  );
}

function ConnectDialog({ target, preset, onClose }: { target: ConnectTarget; preset: ExchangeStatus | null; onClose(): void }) {
  return (
    <Dialog open onOpenChange={onClose} title={preset ? t('Reconnect {name}', { name: preset.name }) : t('Connect {name}', { name: target.name })} description={t('Credentials stay in backend memory unless you save them encrypted below. Unsaved, you enter them again after a restart.')} wide>
      <ConnectForm target={target} preset={preset} onClose={onClose} />
    </Dialog>
  );
}

/** The account's ceilings, as the arm dialog restates them before real orders are allowed. */
export function ArmLimits({ limits }: Readonly<{ limits: RiskSettings }>) {
  return (
    <ul className="mb-3 space-y-1 text-[13px] text-ink-2">
      <li>{t('Up to {maxNotional} USDT per order, {maxLeverage}x leverage', { maxNotional: limits.maxNotional, maxLeverage: limits.maxLeverage })}</li>
      <li>{t('Up to {maxOpenPositions} positions, new orders stop after a {maxDailyLossPct}% daily loss', { maxOpenPositions: limits.maxOpenPositions, maxDailyLossPct: limits.maxDailyLossPct })}</li>
      <li>{t('Agents size each trade to lose at most {maxRiskPerTradePct}% of the equity at its stop loss', { maxRiskPerTradePct: limits.maxRiskPerTradePct })}</li>
    </ul>
  );
}

/**
 * Arms the session in `status`, whose ceilings were on screen. When the server refuses, the
 * account may have been connected again since, so its status is read anew before the refusal is
 * passed on.
 */
export async function postArm(status: ExchangeStatus, confirmation: string) {
  try {
    return await api.post<{ ok: true }>(`/exchange/${exchangeIdOf(status.venue)}/${status.accountId}/arm`, { confirmation, sessionId: status.sessionId });
  } catch (error) {
    await useApp.getState().refresh(['exchange']);
    throw error;
  }
}

/** What was typed, unless it was typed under the ceilings of another session than `status` has. */
export const phraseFor = (typed: { phrase: string; sessionId?: string }, status: ExchangeStatus): string =>
  typed.sessionId === status.sessionId ? typed.phrase : '';

/**
 * `reason` says what is waiting on the arm, such as starting an agent; `onArmed` then does it.
 * `opened` is the account as the owner clicked it. The dialog follows the account from there: once
 * it is connected again its ceilings may differ, so they are shown anew and the phrase starts over.
 */
export function ArmDialog({ status: opened, onClose, onArmed, reason }: Readonly<{ status: ExchangeStatus; onClose(): void; onArmed?(): void; reason?: string }>) {
  const status = useApp((s) => s.exchange.find((e) => e.accountId === opened.accountId)) ?? opened;
  const [openedSession] = useState(opened.sessionId);
  const [typed, setTyped] = useState<{ phrase: string; sessionId?: string }>({ phrase: '' });
  const phrase = phraseFor(typed, status);
  const [busy, setBusy] = useState(false);
  // Cancelling while the arm request is in flight must not start what was waiting on it, such
  // as an Auto agent on real money. The account may still end up armed: the server decides.
  const request = useRef<Cancellable | null>(null);
  // A layout cleanup runs while React removes the dialog, so a parent that drops it without
  // Cancel also stops the answer from starting anything.
  useLayoutEffect(() => () => request.current?.cancel(), []);
  const close = () => {
    request.current?.cancel();
    onClose();
  };
  const arm = async () => {
    const current = cancellable();
    request.current = current;
    setBusy(true);
    const ok = await attempt(() => postArm(status, phrase));
    current.live(() => {
      setBusy(false);
      if (ok) {
        onClose();
        onArmed?.();
      }
    })();
  };
  return (
    <Dialog open onOpenChange={close} title={t('Arm {name}?', { name: status.name })} description={t('Arming allows real orders from you and from running agents. It ends at Stop All, Disarm, or a backend restart, even when the key is saved.')}>
      {reason && <p className="mb-3 text-[13px] text-ink-2" data-testid="arm-reason">{reason}</p>}
      {status.sessionId !== openedSession && (
        <p role="alert" className="mb-3 rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn" data-testid="arm-changed">
          {t("This account's connection changed while this was open. These are its ceilings now. Check them, then type the phrase again.")}
        </p>
      )}
      <ArmLimits limits={status.limits} />
      <p className="mb-3 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down" data-testid="arm-dyor">{t(DYOR_NOTICE)}</p>
      <Field label={t('Type {phrase} to confirm', { phrase: ARM_PHRASE })}>
        <Input autoComplete="off" value={phrase} onChange={(e) => setTyped({ phrase: e.target.value, sessionId: status.sessionId })} aria-label={t('Arm confirmation')} />
      </Field>
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={close}>{t('Cancel')}</Button>
        <Button variant="danger" disabled={busy || phrase !== ARM_PHRASE} onClick={arm}><ShieldAlert /> {t('Arm real orders')}</Button>
      </div>
    </Dialog>
  );
}

/** Sets or clears an exchange account's group name; empty clears it, as the server reads it. */
export const saveGroup = (accountId: string, name: string) =>
  api.put<PaperAccount>(`/accounts/${accountId}/group`, { groupLabel: name.trim() || null });

/**
 * The mount effect behind a dialog's "still open" flag: set on mount, cleared on unmount. Setting
 * it in the setup, not only at creation, matters under Strict Mode, which runs cleanup and setup
 * once more on mount and would otherwise leave a mounted dialog marked closed.
 */
export function trackOpen(open: { current: boolean }): () => void {
  open.current = true;
  return () => {
    open.current = false;
  };
}

/**
 * One Save of the group dialog. `run` gives the saved account, or undefined after a refusal, which
 * `attempt` has already toasted with the server's text: the dialog then stays open to fix it. A
 * save that finishes after the dialog closed touches nothing, so it cannot close the next one.
 */
export async function finishSave(open: { current: boolean }, run: () => Promise<unknown>, setBusy: (busy: boolean) => void, close: () => void) {
  setBusy(true);
  const saved = await run();
  if (!open.current) return;
  setBusy(false);
  if (saved) close();
}

/** The account's group name, which wins over its main account when accounts are grouped. */
function GroupDialog({ status, current, onClose }: Readonly<{ status: ExchangeStatus; current: string; onClose(): void }>) {
  const [name, setName] = useState(current);
  const [busy, setBusy] = useState(false);
  // A save that finishes after this dialog closed must not close the next one the owner opened.
  const open = useRef(true);
  useEffect(() => trackOpen(open), []);
  const close = () => {
    open.current = false;
    onClose();
  };
  const save = () => finishSave(open, () => attempt(() => saveGroup(status.accountId, name)), setBusy, close);
  return (
    <Dialog open onOpenChange={close} title={t('Group {name}', { name: status.name })} description={t('Accounts with the same group name on the same exchange and environment are listed together. Leave it empty to group by main account. Arming and limits stay per account.')}>
      <Field label={t('Group name')}><Input value={name} autoComplete="off" onChange={(e) => setName(e.target.value)} placeholder={t('Desk A')} /></Field>
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={close}>{t('Cancel')}</Button>
        <Button variant="primary" disabled={busy} onClick={save}>{t('Save')}</Button>
      </div>
    </Dialog>
  );
}

/** The statuses in the order of their account groups; one whose account has not loaded yet trails in a group with no title. */
export function groupStatuses(statuses: ExchangeStatus[], accounts: PaperAccount[]) {
  const byId = new Map(accounts.map((a) => [a.id, a]));
  const known = statuses.flatMap((s) => byId.get(s.accountId) ?? []);
  const groups: { key: string; title: string | null; rows: { status: ExchangeStatus; account?: PaperAccount }[] }[] = groupAccounts(known).map((g) => ({
    key: g.key,
    title: g.title,
    rows: g.accounts.map((account) => ({ status: statuses.find((s) => s.accountId === account.id)!, account })),
  }));
  const loose = statuses.filter((s) => !byId.has(s.accountId));
  if (loose.length > 0) groups.push({ key: 'loading', title: null, rows: loose.map((status) => ({ status })) });
  return groups;
}

/**
 * One account. Without its plugin the account has no session, so the server cannot list its
 * positions on OKX; the notice says what that means for any open ones in every case.
 */
export function StatusRow({ status, account, onReconnect, onArm, reconnectReady = true }: Readonly<{ status: ExchangeStatus; account?: PaperAccount; onReconnect(): void; onArm(): void; reconnectReady?: boolean }>) {
  const dateTime = useDateTime();
  const [naming, setNaming] = useState(false);
  const real = isLiveVenue(status.venue);
  const exchange = exchangeIdOf(status.venue) ?? 'okx';
  const missing = status.plugin.state === 'missing';
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3" data-testid="exchange-row">
      <span className="font-semibold">{status.name}</span>
      <VenueBadge venue={status.venue} />
      {account?.masterUid && <span className="text-xs text-ink-3" data-testid="sub-account">{t('Sub-account of {masterUid}', { masterUid: account.masterUid })}</span>}
      {!status.connected ? (
        <Badge tone="warn">{t('Not connected')}</Badge>
      ) : status.healthy ? (
        <Badge tone="up">{t('In sync')}</Badge>
      ) : (
        <Badge tone="down" title={status.error ?? undefined}>{t('Sync lost')}</Badge>
      )}
      {real && status.connected && (status.armed ? <Badge tone="down">{t('Armed')}</Badge> : <Badge>{t('Disarmed')}</Badge>)}
      {status.saved && <Badge tone="info" title={t('Encrypted with your master password')}>{t('Key saved')}</Badge>}
      {status.canTransfer === true && status.connected && <Badge tone="warn" title={t(TRANSFER_WARNING)}>{t('Can transfer funds')}</Badge>}
      <span className="num text-xs text-ink-3">{status.lastSyncAt ? dateTime(status.lastSyncAt) : ''}</span>
      <span className="ml-auto flex gap-1">
        {!status.connected && !missing && (
          reconnectReady ? (
            <Button size="sm" onClick={onReconnect}><Link2 /> {t('Reconnect')}</Button>
          ) : (
            <Button size="sm" disabled title={t("{exchange}'s plugin is loading or unavailable, so its credential fields are not known yet.", { exchange: exchangeName(exchange) })}><Link2 /> {t('Reconnect')}</Button>
          )
        )}
        {/* Until the account loads its row sits in the untitled group, and regrouping it would drop an open editor. */}
        <Button size="sm" variant="ghost" disabled={!account} title={account ? undefined : t('Loading the account…')} onClick={() => setNaming(true)}><Tags /> {t('Group')}</Button>
        {status.connected && real && !status.armed && <Button size="sm" variant="danger" onClick={onArm}><ShieldAlert /> {t('Arm')}</Button>}
        {status.connected && real && status.armed && (
          <Button size="sm" onClick={() => attempt(() => api.post(`/exchange/${exchange}/${status.accountId}/disarm`))}><ShieldOff /> {t('Disarm')}</Button>
        )}
        {status.connected && (
          <Button size="sm" variant="ghost" onClick={() => attempt(() => api.post(`/exchange/${exchange}/${status.accountId}/disconnect`))}><Unplug /> {t('Disconnect')}</Button>
        )}
      </span>
      {status.canTransfer === true && status.connected && (
        <p className="w-full rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn" data-testid="transfer-warning">{t(TRANSFER_WARNING)}</p>
      )}
      {status.permissionsUnverified === true && status.connected && (
        <p className="w-full rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn" data-testid="permissions-warning">{permissionsUnverifiedWarning(exchangeName(exchange))}</p>
      )}
      {status.connected && (status.unprotectedFills ?? []).map((fill) => (
        <p key={`${fill.symbol}:${fill.side}`} role="alert" className="flex w-full items-start gap-2 rounded-md bg-down-soft px-3 py-2 text-[13px] text-down" data-testid="unprotected-fill">
          <TriangleAlert className="mt-0.5 size-4 shrink-0" />
          {unprotectedFillWarning(fill)}
        </p>
      ))}
      {missing && <MissingPluginNotice name={exchangeName(exchange)} hasPositions />}
      {naming && <GroupDialog status={status} current={account?.groupLabel ?? ''} onClose={() => setNaming(false)} />}
    </div>
  );
}

/** The account rows under their group titles, exchange first; within a group, a main account leads the subs that report it. */
export function StatusGroups({ statuses, accounts, targets, onReconnect, onArm }: Readonly<{
  statuses: ExchangeStatus[];
  accounts: PaperAccount[];
  targets: ConnectTarget[];
  onReconnect(status: ExchangeStatus, target: ConnectTarget): void;
  onArm(status: ExchangeStatus): void;
}>) {
  return groupStatuses(statuses, accounts).map((group) => (
    <div key={group.key}>
      {group.title && <h3 className="px-5 pt-3 text-xs font-semibold text-ink-2" data-testid="account-group">{group.title}</h3>}
      {group.rows.map(({ status, account }) => (
        <StatusRow
          key={status.accountId}
          status={status}
          account={account}
          reconnectReady={reconnectTarget(status, targets) !== null}
          onReconnect={() => {
            const target = reconnectTarget(status, targets);
            if (target) onReconnect(status, target);
          }}
          onArm={() => onArm(status)}
        />
      ))}
    </div>
  ));
}

export function ExchangeCard() {
  const exchange = useApp((s) => s.exchange);
  const accounts = useApp((s) => s.accounts);
  const [connecting, setConnecting] = useState<{ target: ConnectTarget; preset: ExchangeStatus | null } | null>(null);
  const [arming, setArming] = useState<ExchangeStatus | null>(null);
  const { data: plugins } = useQuery(() => api.get<ExchangePluginList>('/exchange-plugins'), [], ['exchange']);
  // While the list loads OKX's button stays; the server refuses a connect without a plugin anyway.
  const targets = connectTargets(plugins);
  const okxMissing = !!plugins && !targets.some((t) => t.id === 'okx');
  return (
    <Card>
      <CardHeader
        title={t('Exchange trading')}
        description={t('Lets you and your agents place orders on your exchange accounts. Exchange accounts appear under the Live data source.')}
        action={
          <div className="flex flex-wrap gap-2">
            {targets.map((target) => (
              <Button key={target.id} variant="primary" onClick={() => setConnecting({ target, preset: null })}><Link2 /> {t('Connect {name}', { name: target.name })}</Button>
            ))}
          </div>
        }
      />
      {okxMissing && <div className="px-5 pb-3"><MissingPluginNotice name="OKX" hasPositions={false} /></div>}
      <StatusGroups
        statuses={exchange}
        accounts={accounts}
        targets={targets}
        onReconnect={(status, target) => setConnecting({ target, preset: status })}
        onArm={setArming}
      />
      {connecting && <ConnectDialog target={connecting.target} preset={connecting.preset} onClose={() => setConnecting(null)} />}
      {arming && <ArmDialog status={arming} onClose={() => setArming(null)} />}
    </Card>
  );
}
