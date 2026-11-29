import { Link2, ShieldAlert, ShieldOff, TriangleAlert, Unplug } from 'lucide-react';
import { useLayoutEffect, useRef, useState } from 'react';
import { ARM_PHRASE, DEFAULT_LIVE_LIMITS, type ExchangePluginList, type ExchangeStatus, type PositionView, type RiskSettings } from '@mochiprep/shared';
import { api } from '@/lib/api';
import { cancellable, type Cancellable } from '@/lib/cancellable';

import { DYOR_NOTICE } from '@/lib/notices';
import { attempt, useApp, useDateTime, useQuery } from '@/store';
import { MissingPluginNotice } from './ExchangesCard';
import { VenueBadge } from './trading';
import { Badge, Button, Card, CardHeader, Dialog, Field, Input, Select } from './ui';

type Environment = 'OKX_DEMO' | 'OKX_LIVE';

function ConnectDialog({ preset, onClose }: { preset: ExchangeStatus | null; onClose(): void }) {
  const [environment, setEnvironment] = useState<Environment>(preset?.venue === 'OKX_LIVE' ? 'OKX_LIVE' : 'OKX_DEMO');
  const [name, setName] = useState(preset?.name ?? '');
  const [apiKey, setApiKey] = useState('');
  const [secretKey, setSecretKey] = useState('');
  const [passphrase, setPassphrase] = useState('');
  const [limits, setLimits] = useState<RiskSettings>(preset?.limits ?? DEFAULT_LIVE_LIMITS);
  const [busy, setBusy] = useState(false);
  const toast = useApp((s) => s.toast);
  const unlocked = useApp((s) => s.vault === 'UNLOCKED');
  const [remember, setRemember] = useState(preset?.saved ?? false);

  const connect = async () => {
    setBusy(true);
    const ok = await attempt(() => api.post('/exchange/okx/connect', { name, environment, apiKey, secretKey, passphrase, limits, remember: remember && unlocked }));
    setBusy(false);
    if (ok) {
      toast('info', 'Connected to OKX.');
      onClose();
    }
  };

  const limit = (label: string, key: 'maxNotional' | 'maxLeverage' | 'maxDailyLossPct' | 'maxOpenPositions') => (
    <Field label={label}>
      <Input type="number" min={0} step="any" value={limits[key]} onChange={(e) => setLimits({ ...limits, [key]: Number(e.target.value) })} />
    </Field>
  );

  return (
    <Dialog open onOpenChange={onClose} title={preset ? `Reconnect ${preset.name}` : 'Connect OKX'} description="Credentials stay in backend memory unless you save them encrypted below. Unsaved, you enter them again after a restart." wide>
      <div className="grid gap-3 sm:grid-cols-2">
        <Field label="Environment" hint="Try Demo Trading first: it needs a key created in OKX demo mode.">
          <Select value={environment} disabled={!!preset} onChange={(e) => setEnvironment(e.target.value as Environment)}>
            <option value="OKX_DEMO">Demo Trading (virtual funds)</option>
            <option value="OKX_LIVE">Live (REAL MONEY)</option>
          </Select>
        </Field>
        <Field label="Account name"><Input value={name} disabled={!!preset} onChange={(e) => setName(e.target.value)} placeholder="My OKX" /></Field>
        <Field label="API key"><Input type="password" autoComplete="off" value={apiKey} onChange={(e) => setApiKey(e.target.value)} /></Field>
        <Field label="Secret key"><Input type="password" autoComplete="off" value={secretKey} onChange={(e) => setSecretKey(e.target.value)} /></Field>
        <Field label="Passphrase" className="sm:col-span-2"><Input type="password" autoComplete="off" value={passphrase} onChange={(e) => setPassphrase(e.target.value)} /></Field>
        <label className="flex items-start gap-2 text-xs text-ink-2 sm:col-span-2">
          <input type="checkbox" className="mt-0.5 accent-[var(--accent)]" disabled={!unlocked} checked={remember && unlocked} onChange={(e) => setRemember(e.target.checked)} />
          <span>
            Save encrypted with my master password{' '}
            <span className="block text-[11px] text-ink-3">
              {unlocked
                ? 'Reconnects when you unlock after a restart. Real accounts still start disarmed. Disconnecting deletes the saved key.'
                : 'Set and unlock a master password in Settings to use this.'}
            </span>
          </span>
        </label>
      </div>
      <h3 className="mt-4 mb-2 text-sm font-semibold">Account ceilings</h3>
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
        {limit('Max per order (USDT)', 'maxNotional')}
        {limit('Max leverage (x)', 'maxLeverage')}
        {limit('Max daily loss (%)', 'maxDailyLossPct')}
        {limit('Max positions', 'maxOpenPositions')}
      </div>
      <p className="mt-3 text-xs text-ink-3">
        Enforced on every order from you or any agent. A stop loss is always required. The key must be Trade only: a key with withdrawal permission is refused. The OKX account must use one-way position mode.
      </p>
      {environment === 'OKX_LIVE' && (
        <p className="mt-3 flex items-start gap-2 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down">
          <TriangleAlert className="mt-0.5 size-4 shrink-0" />
          This connects real funds. MochiPrep's OKX integration has only been tested against a simulated exchange, so use small limits, and try Demo Trading first.
        </p>
      )}
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onClose}>Cancel</Button>
        <Button variant="primary" disabled={busy || !name.trim() || !apiKey.trim() || !secretKey.trim() || !passphrase.trim()} onClick={connect}>
          <Link2 /> {busy ? 'Verifying...' : 'Verify and connect'}
        </Button>
      </div>
    </Dialog>
  );
}

/** `reason` says what is waiting on the arm, such as starting an agent; `onArmed` then does it. */
export function ArmDialog({ status, onClose, onArmed, reason }: Readonly<{ status: ExchangeStatus; onClose(): void; onArmed?(): void; reason?: string }>) {
  const [phrase, setPhrase] = useState('');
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
    const ok = await attempt(() => api.post(`/exchange/okx/${status.accountId}/arm`, { confirmation: phrase }));
    current.live(() => {
      setBusy(false);
      if (ok) {
        onClose();
        onArmed?.();
      }
    })();
  };
  return (
    <Dialog open onOpenChange={close} title={`Arm ${status.name}?`} description="Arming allows real orders from you and from running agents. It ends at Stop All, Disarm, or a backend restart, even when the key is saved.">
      {reason && <p className="mb-3 text-[13px] text-ink-2" data-testid="arm-reason">{reason}</p>}
      <ul className="mb-3 space-y-1 text-[13px] text-ink-2">
        <li>Up to {status.limits.maxNotional} USDT per order, {status.limits.maxLeverage}x leverage</li>
        <li>Up to {status.limits.maxOpenPositions} positions, new orders stop after a {status.limits.maxDailyLossPct}% daily loss</li>
      </ul>
      <p className="mb-3 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down" data-testid="arm-dyor">{DYOR_NOTICE}</p>
      <Field label={`Type ${ARM_PHRASE} to confirm`}>
        <Input autoComplete="off" value={phrase} onChange={(e) => setPhrase(e.target.value)} aria-label="Arm confirmation" />
      </Field>
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={close}>Cancel</Button>
        <Button variant="danger" disabled={busy || phrase !== ARM_PHRASE} onClick={arm}><ShieldAlert /> Arm real orders</Button>
      </div>
    </Dialog>
  );
}

/** Whether closing is impossible matters only while positions are open, so it asks. */
function MissingPluginRow({ status }: Readonly<{ status: ExchangeStatus }>) {
  const { data: positions } = useQuery(() => api.get<PositionView[]>(`/accounts/${status.accountId}/positions`), [status.accountId], ['positions']);
  return <MissingPluginNotice name="OKX" hasPositions={(positions ?? []).some((p) => p.status === 'OPEN')} />;
}

function StatusRow({ status, onReconnect, onArm }: { status: ExchangeStatus; onReconnect(): void; onArm(): void }) {
  const dateTime = useDateTime();
  const real = status.venue === 'OKX_LIVE';
  const missing = status.plugin.state === 'missing';
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3" data-testid="exchange-row">
      <span className="font-semibold">{status.name}</span>
      <VenueBadge venue={status.venue} />
      {!status.connected ? (
        <Badge tone="warn">Not connected</Badge>
      ) : status.healthy ? (
        <Badge tone="up">In sync</Badge>
      ) : (
        <Badge tone="down" title={status.error ?? undefined}>Sync lost</Badge>
      )}
      {real && status.connected && (status.armed ? <Badge tone="down">Armed</Badge> : <Badge>Disarmed</Badge>)}
      {status.saved && <Badge tone="info" title="Encrypted with your master password">Key saved</Badge>}
      <span className="num text-xs text-ink-3">{status.lastSyncAt ? dateTime(status.lastSyncAt) : ''}</span>
      <span className="ml-auto flex gap-1">
        {!status.connected && !missing && <Button size="sm" onClick={onReconnect}><Link2 /> Reconnect</Button>}
        {status.connected && real && !status.armed && <Button size="sm" variant="danger" onClick={onArm}><ShieldAlert /> Arm</Button>}
        {status.connected && real && status.armed && (
          <Button size="sm" onClick={() => attempt(() => api.post(`/exchange/okx/${status.accountId}/disarm`))}><ShieldOff /> Disarm</Button>
        )}
        {status.connected && (
          <Button size="sm" variant="ghost" onClick={() => attempt(() => api.post(`/exchange/okx/${status.accountId}/disconnect`))}><Unplug /> Disconnect</Button>
        )}
      </span>
      {missing && <MissingPluginRow status={status} />}
    </div>
  );
}

export function ExchangeCard() {
  const exchange = useApp((s) => s.exchange);
  const [connecting, setConnecting] = useState<ExchangeStatus | 'new' | null>(null);
  const [arming, setArming] = useState<ExchangeStatus | null>(null);
  const { data: plugins } = useQuery(() => api.get<ExchangePluginList>('/exchange-plugins'), [], ['exchange']);
  // While the list loads the button stays; the server refuses a connect without a plugin anyway.
  const canConnect = !plugins || plugins.installed.some((p) => p.id === 'okx' && p.state !== 'invalid');
  return (
    <Card>
      <CardHeader
        title="OKX trading"
        description="Lets you and your agents place orders on OKX. Exchange accounts appear under Live OKX."
        action={canConnect && <Button variant="primary" onClick={() => setConnecting('new')}><Link2 /> Connect OKX</Button>}
      />
      {!canConnect && <div className="px-5 pb-3"><MissingPluginNotice name="OKX" hasPositions={false} /></div>}
      {exchange.map((status) => (
        <StatusRow key={status.accountId} status={status} onReconnect={() => setConnecting(status)} onArm={() => setArming(status)} />
      ))}
      {connecting && <ConnectDialog preset={connecting === 'new' ? null : connecting} onClose={() => setConnecting(null)} />}
      {arming && <ArmDialog status={arming} onClose={() => setArming(null)} />}
    </Card>
  );
}
