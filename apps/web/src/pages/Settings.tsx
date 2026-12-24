import { KeyRound, Pencil, Plug, Plus, ShieldCheck, Trash2, X } from 'lucide-react';
import { ExchangeCard } from '@/components/ExchangeCard';
import { ExchangesCard } from '@/components/ExchangesCard';
import { IntegrationsCard } from '@/components/IntegrationsCard';
import { NewsSourcesCard } from '@/components/NewsPanel';
import { NotificationsCard } from '@/components/NotificationsCard';
import { LanguageFields } from '@/components/LanguageFields';
import { DesktopSettings } from '@/components/LauncherControls';
import { PairsCard } from '@/components/PairsCard';
import { useMemo, useState } from 'react';
import type { ProviderKind, ProviderView } from '@mochiprep/shared';
import { PageTitle } from '@/components/Shell';
import { VaultCard } from '@/components/VaultCard';
import { Badge, Button, Card, CardHeader, Dialog, Field, Input, Select, Tabs, Textarea } from '@/components/ui';
import { api } from '@/lib/api';
import { formatDateTime, listTimeZones, resolveTimeZone } from '@/lib/display';
import { COLOR_PRESETS, directionPalette, type ColorPreset } from '@/lib/direction-colors';
import { pct } from '@/lib/format';
import { attempt, useApp, useQuery } from '@/store';
import { msg, rich, t, tn } from '@/lib/i18n';

const KINDS: { value: Exclude<ProviderKind, 'MOCK'>; label: string; baseUrl: string; model: string }[] = [
  { value: 'OPENAI_COMPATIBLE', label: msg('OpenAI-compatible (custom URL)'), baseUrl: 'http://localhost:11434/v1', model: '' },
  { value: 'OPENAI', label: 'OpenAI', baseUrl: '', model: '' },
  { value: 'ANTHROPIC', label: 'Anthropic Claude', baseUrl: '', model: 'claude-sonnet-5-5' },
  { value: 'GEMINI', label: 'Google Gemini', baseUrl: '', model: '' },
  { value: 'DEEPSEEK', label: 'DeepSeek', baseUrl: '', model: 'deepseek-flash' },
  { value: 'OPENCODE', label: 'OpenCode', baseUrl: '', model: 'deepseek-v4.1-flash' },
  { value: 'OPENROUTER', label: 'OpenRouter', baseUrl: '', model: '' },
];

function parseHeaders(text: string): Record<string, string> {
  const entries = text.split('\n').flatMap((line) => {
    const colon = line.indexOf(':');
    return line.trim() && colon > 0 ? [[line.slice(0, colon).trim(), line.slice(colon + 1).trim()]] : [];
  });
  return Object.fromEntries(entries);
}

function ProviderDialog({ provider, onClose }: { provider: ProviderView | null; onClose(): void }) {
  const [kind, setKind] = useState<(typeof KINDS)[number]['value']>(provider && provider.kind !== 'MOCK' ? provider.kind : 'OPENAI_COMPATIBLE');
  const [name, setName] = useState(provider?.name ?? '');
  const [baseUrl, setBaseUrl] = useState(provider?.baseUrl ?? KINDS[0]!.baseUrl);
  const [model, setModel] = useState(provider?.defaultModel ?? '');
  const [inputPrice, setInputPrice] = useState(provider?.inputPricePerMTok?.toString() ?? '');
  const [outputPrice, setOutputPrice] = useState(provider?.outputPricePerMTok?.toString() ?? '');
  const [headers, setHeaders] = useState('');
  const savedHeaders = provider?.headerNames ?? [];

  const pickKind = (value: typeof kind) => {
    const preset = KINDS.find((k) => k.value === value)!;
    setKind(value);
    setBaseUrl(preset.baseUrl);
    if (!provider) setModel(preset.model);
  };

  const save = async () => {
    const body = {
      name,
      kind,
      baseUrl: baseUrl.trim() || null,
      defaultModel: model,
      inputPricePerMTok: inputPrice === '' ? null : Number(inputPrice),
      outputPricePerMTok: outputPrice === '' ? null : Number(outputPrice),
      // Left empty on edit, the saved headers stay: their values are not sent back to fill in.
      ...(headers.trim() || !provider ? { extraHeaders: parseHeaders(headers) } : {}),
    };
    const ok = await attempt(() => (provider ? api.put(`/providers/${provider.id}`, body) : api.post('/providers', body)));
    if (ok) onClose();
  };

  return (
    <Dialog open onOpenChange={onClose} title={provider ? t('Edit {name}', { name: provider.name }) : t('Add AI provider')}>
      <div className="space-y-3">
        <Field label={t('Type')}>
          <Select value={kind} onChange={(e) => pickKind(e.target.value as typeof kind)}>
            {KINDS.map((k) => <option key={k.value} value={k.value}>{t(k.label)}</option>)}
          </Select>
        </Field>
        <Field label={t('Display name')}><Input value={name} onChange={(e) => setName(e.target.value)} placeholder={t('My provider')} /></Field>
        <Field label={t('Base URL')} hint={kind === 'OPENAI_COMPATIBLE' ? t('Up to and including /v1.') : t('Leave empty for the official endpoint.')}>
          <Input value={baseUrl} onChange={(e) => setBaseUrl(e.target.value)} />
        </Field>
        <Field label={t('Default model')}><Input value={model} onChange={(e) => setModel(e.target.value)} placeholder={t('Exact model identifier')} /></Field>
        <div className="grid grid-cols-2 gap-3">
          <Field label={t('Input $ / 1M tokens')}><Input type="number" min={0} step="any" value={inputPrice} onChange={(e) => setInputPrice(e.target.value)} /></Field>
          <Field label={t('Output $ / 1M tokens')}><Input type="number" min={0} step="any" value={outputPrice} onChange={(e) => setOutputPrice(e.target.value)} /></Field>
        </div>
        <Field
          label={t('Extra headers')}
          hint={savedHeaders.length ? t('Saved: {savedHeaders}. Leave empty to keep them, or enter new ones to replace them.', { savedHeaders: savedHeaders.join(', ') }) : t('Optional, for gateways that need them. One "Name: value" per line. Saved unencrypted, even with a master password.')}
        >
          <Textarea className="num h-20 text-xs" autoComplete="off" spellCheck={false} value={headers} onChange={(e) => setHeaders(e.target.value)} placeholder={'HTTP-Referer: https://example.com\nX-Title: MochiPrep'} />
        </Field>
        <p className="text-[11px] text-ink-3">{t("Prices are optional. They are only used to estimate cost, so enter your provider's current rates.")}</p>
      </div>
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onClose}>{t('Cancel')}</Button>
        <Button variant="primary" disabled={!name.trim() || !model.trim()} onClick={save}>{t('Save')}</Button>
      </div>
    </Dialog>
  );
}

function ProviderRow({ provider, onEdit }: { provider: ProviderView; onEdit(): void }) {
  const [key, setKey] = useState('');
  const [testing, setTesting] = useState(false);
  const toast = useApp((s) => s.toast);

  const saveKey = async () => {
    const ok = await attempt(() => api.put(`/providers/${provider.id}/key`, { apiKey: key }));
    if (ok) {
      setKey('');
      toast('info', t('Key saved.'));
    }
  };
  const test = async () => {
    setTesting(true);
    const result = await attempt(() => api.post<{ sample: string }>(`/providers/${provider.id}/test`, {}));
    setTesting(false);
    if (result) toast('info', t('Connected. Reply: {sample}', { sample: result.sample }));
  };

  return (
    <div className="border-t border-line px-5 py-3" data-testid="provider-row">
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-semibold">{provider.name}</span>
        <Badge>{provider.kind.replaceAll('_', ' ')}</Badge>
        {provider.requiresKey ? (
          provider.hasKey ? <Badge tone="up"><KeyRound /> {t('Key saved')}</Badge> : <Badge tone="warn"><KeyRound /> {t('Key needed')}</Badge>
        ) : (
          <Badge tone="info">{t('No key needed')}</Badge>
        )}
        <span className="num text-xs text-ink-3">{provider.defaultModel}</span>
        {provider.headerNames.length > 0 && <Badge title={provider.headerNames.join(', ')}>{tn('{n} extra header', '{n} extra headers', provider.headerNames.length)}</Badge>}
        {provider.requiresKey && (
          <span className="ml-auto flex gap-1">
            <Button size="sm" disabled={!provider.hasKey || testing} onClick={test}><Plug /> {t('Test')}</Button>
            <Button size="icon" variant="ghost" aria-label={t('Edit {name}', { name: provider.name })} onClick={onEdit}><Pencil /></Button>
            <Button size="icon" variant="ghost" aria-label={t('Delete {name}', { name: provider.name })} onClick={() => attempt(() => api.del(`/providers/${provider.id}`))}><Trash2 /></Button>
          </span>
        )}
      </div>
      {provider.requiresKey && (
        <div className="mt-2 flex max-w-lg gap-2">
          <Input type="password" autoComplete="off" aria-label={t('API key for {name}', { name: provider.name })} value={key} onChange={(e) => setKey(e.target.value)} placeholder={provider.hasKey ? t('Replace the key') : t('Paste your API key')} />
          <Button disabled={!key.trim()} onClick={saveKey}>{t('Save key')}</Button>
          {provider.hasKey && (
            <Button variant="ghost" onClick={() => attempt(() => api.del(`/providers/${provider.id}/key`))}><X /> {t('Delete key')}</Button>
          )}
        </div>
      )}
    </div>
  );
}

const COLOR_NAMES: Record<string, string> = { red: msg('Red'), green: msg('Green'), blue: msg('Blue') };

function DisplayCard() {
  const timeZone = useApp((s) => s.timeZone);
  const colors = useApp((s) => s.directionColors);
  const theme = useApp((s) => s.theme);
  const palette = directionPalette(colors, theme);
  const setTimeZone = useApp((s) => s.setTimeZone);
  const setColors = useApp((s) => s.setDirectionColors);
  const zones = useMemo(() => listTimeZones().filter((zone) => zone !== 'UTC'), []);
  const now = Date.now();

  return (
    <Card data-testid="display-card">
      <CardHeader title={t('Display')} description={t('Saved in this browser only. Stored data and the API keep UTC timestamps; this changes how they are shown.')} />
      <LanguageFields />
      <div className="grid gap-4 px-5 pb-4 sm:grid-cols-2">
        <Field label={t('Time zone')} hint={t('Times show as ISO 8601 with the offset, for example {now}.', { now: formatDateTime(now, timeZone) })}>
          <Select value={timeZone} onChange={(e) => setTimeZone(e.target.value)} data-testid="time-zone">
            <option value="local">{t('Browser local ({zone})', { zone: resolveTimeZone('local') })}</option>
            <option value="UTC">UTC</option>
            <optgroup label={t('All time zones')}>
              {zones.map((zone) => <option key={zone} value={zone}>{zone}</option>)}
            </optgroup>
          </Select>
        </Field>
        <div>
          <span className="mb-1 block text-xs font-semibold text-ink-2">{t('Up and down colors')}</span>
          <Select aria-label={t('Up and down color preset')} value={colors.preset} onChange={(e) => {
            if (e.target.value === 'custom') setColors({ preset: 'custom', ...palette });
            else setColors({ preset: e.target.value as ColorPreset });
          }}>
            {COLOR_PRESETS.map((preset) => <option key={preset} value={preset}>{preset.split('-').map((name) => t(COLOR_NAMES[name] ?? name)).join(' / ')}</option>)}
            <option value="custom">{t('Custom')}</option>
          </Select>
          <div className="mt-2 flex gap-4">
            {(['rise', 'fall'] as const).map((direction) => <label key={direction} className="flex items-center gap-2 text-xs text-ink-2">
              {direction === 'rise' ? t('Up / {long}') : t('Down / {short}')}
              <input type="color" aria-label={direction === 'rise' ? t('Up color') : t('Down color')} value={palette[direction]}
                onChange={(e) => {
                  const current = useApp.getState();
                  setColors({ preset: 'custom', ...directionPalette(current.directionColors, current.theme), [direction]: e.target.value });
                }}
                className="h-8 w-10 cursor-pointer rounded border border-line bg-surface-2" />
            </label>)}
          </div>
          <span className="mt-1 block text-[11px] text-ink-3">
            {rich('Applies to prices, {pnl}, {long} and {short}, and charts: {up} {down}. Warnings and errors stay red.', {
              up: <span className="num font-semibold text-rise">{pct(1.25)}</span>,
              down: <span className="num font-semibold text-fall">{pct(-1.25)}</span>,
            })}
          </span>
        </div>
      </div>
    </Card>
  );
}

type LogPreference = { retention: number; available: boolean };

function OperationLogsCard() {
  const { data, error, reload } = useQuery(() => api.get<LogPreference>('/settings/operation-logs'), []);
  const [draft, setDraft] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const text = draft ?? String(data?.retention ?? '');
  const retention = Number(text);
  const valid = text.trim() !== '' && Number.isInteger(retention) && retention >= -1 && retention <= 2_147_483_647;
  const save = async () => {
    setSaving(true);
    const saved = await attempt(() => api.put<LogPreference>('/settings/operation-logs', { retention }));
    setSaving(false);
    if (saved) {
      setDraft(String(saved.retention));
      reload();
      useApp.getState().toast('info', t('Log retention saved'));
    }
  };
  return (
    <Card>
      <CardHeader title={t('Operation logs')} description={t('The backend writes operation results to the logs folder in its data directory.')} />
      {error && <p className="px-5 pb-4 text-sm text-down">{error}</p>}
      {data && !data.available && <p className="px-5 pb-4 text-sm text-down">{t('Operation logs are unavailable.')}</p>}
      {data?.available && (
        <div className="flex flex-wrap items-end gap-3 px-5 pb-4">
          <Field label={t('Dated logs to keep')} hint={t('0 keeps only latest.log. −1 keeps every dated log.')}>
            <Input type="number" min={-1} step={1} value={text} disabled={saving} onChange={(event) => setDraft(event.target.value)} />
          </Field>
          <Button disabled={saving || !valid} onClick={save}>{t('Save log retention')}</Button>
        </div>
      )}
    </Card>
  );
}

type SyncPreference = { graceSeconds: number };

export const MAX_SYNC_GRACE_SECONDS = 3600;

/** The grace period typed in the field, or null when the server would refuse it. */
export function parseSyncGrace(text: string): number | null {
  const seconds = Number(text);
  return text.trim() !== '' && Number.isInteger(seconds) && seconds >= 0 && seconds <= MAX_SYNC_GRACE_SECONDS ? seconds : null;
}

function SyncGraceCard() {
  const { data, error, reload } = useQuery(() => api.get<SyncPreference>('/settings/exchange-sync'), []);
  const [draft, setDraft] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const text = draft ?? String(data?.graceSeconds ?? '');
  const graceSeconds = parseSyncGrace(text);
  const save = async () => {
    if (graceSeconds === null) return;
    setSaving(true);
    const saved = await attempt(() => api.put<SyncPreference>('/settings/exchange-sync', { graceSeconds }));
    setSaving(false);
    if (saved) {
      setDraft(String(saved.graceSeconds));
      reload();
      useApp.getState().toast('info', t('Sync grace period saved'));
    }
  };
  return (
    <Card>
      <CardHeader
        title={t('Exchange sync')}
        description={t('Exchange accounts sync every 5 seconds. New positions are refused while a sync is failing. Agents pause only once syncs have kept failing for this long, so a brief connection drop does not stop them; you resume paused agents yourself.')}
      />
      {error && <p className="px-5 pb-4 text-sm text-down">{error}</p>}
      {data && (
        <div className="flex flex-wrap items-end gap-3 px-5 pb-4">
          <Field label={t('Grace period (seconds)')} hint={t('0 pauses agents at the first failed sync. Up to {max}.', { max: MAX_SYNC_GRACE_SECONDS })}>
            <Input type="number" min={0} max={MAX_SYNC_GRACE_SECONDS} step={1} value={text} disabled={saving} onChange={(event) => setDraft(event.target.value)} />
          </Field>
          <Button disabled={saving || graceSeconds === null} onClick={save}>{t('Save grace period')}</Button>
        </div>
      )}
    </Card>
  );
}

export function SettingsPage() {
  const providers = useApp((s) => s.providers);
  const vault = useApp((s) => s.vault);
  const tab = useApp((s) => s.tab);
  const setPage = useApp((s) => s.setPage);
  const [editing, setEditing] = useState<ProviderView | 'new' | null>(null);

  return (
    <>
      <PageTitle title={t('Settings')} />
      <Tabs
        page
        value={tab ?? 'general'}
        onChange={(next) => setPage('settings', next)}
        tabs={[
          { id: 'general', label: t('General') },
          { id: 'ai', label: 'AI' },
          { id: 'exchanges', label: t('Exchanges') },
          { id: 'notifications', label: t('Notifications') },
          { id: 'integrations', label: t('Integrations') },
          { id: 'security', label: t('Security') },
        ]}
      >
      <div className="space-y-4">
        {(tab ?? 'general') === 'general' && <>
          <DesktopSettings />
          <DisplayCard />
          <OperationLogsCard />
        </>}
        {tab === 'ai' && <>
        <Card>
          <CardHeader
            title={t('AI providers')}
            description={t('Bring your own key. Calls leave from the local backend, straight to the provider you configure.')}
            action={<Button variant="primary" onClick={() => setEditing('new')}><Plus /> {t('Add provider')}</Button>}
          />
          {providers.map((p) => <ProviderRow key={p.id} provider={p} onEdit={() => setEditing(p)} />)}
          <p className="flex items-center gap-2 border-t border-line px-5 py-3 text-xs text-ink-3">
            <ShieldCheck className={`size-4 shrink-0 ${vault === 'OFF' ? 'text-warn' : 'text-up'}`} />
            {vault === 'OFF'
              ? t('AI keys are saved unencrypted in the local database (.mochiprep, readable only by your user) and survive restarts. Anyone who can read that file can read them. Set a master password under Security to encrypt them.')
              : t('AI keys are saved encrypted with your master password and load when you unlock.')}{' '}
            {t('They are never sent to the browser.')}
          </p>
        </Card>

        <NewsSourcesCard />
        </>}
        {tab === 'exchanges' && <ExchangeCard />}
        {/* Never taken away: an upload that ends while another category is open still asks for its approval. */}
        <div hidden={tab !== 'exchanges'}><ExchangesCard /></div>
        {tab === 'exchanges' && <>
          <PairsCard />
          <SyncGraceCard />
        </>}
        {tab === 'notifications' && <NotificationsCard />}
        {/* Kept for the same reason as the exchange plugins. */}
        <div hidden={tab !== 'integrations'}><IntegrationsCard /></div>
        {tab === 'security' && <VaultCard />}
      </div>
      </Tabs>
      {editing && <ProviderDialog provider={editing === 'new' ? null : editing} onClose={() => setEditing(null)} />}
    </>
  );
}
