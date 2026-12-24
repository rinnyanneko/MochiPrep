import { Copy, FileDown, FileUp, Pencil, Plus, RotateCcw, SlidersHorizontal, Trash2 } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { DEFAULT_RISK_SETTINGS, MAX_TRAILING_STAGES, TIMEFRAMES, type AgentTemplate, type AgentTemplateFields, type DataSource, type RiskLevel, type RiskSettings, type Timeframe } from '@mochiprep/shared';
import { ExportDialog } from '@/components/ExportDialog';
import { Badge, Button, Dialog, Field, Input, Segmented, Select, Textarea, type Tone } from '@/components/ui';
import { api } from '@/lib/api';
import { higherConfidence, tighterCeilings } from '@/lib/ceilings';
import { duplicateTemplate, exportTemplates, importNames, importReport, intervalOptions, parseTemplateFile, RISK_LEVELS, riskLevelLabel, templateBody, withStagedExit, withTrailInstead, type AgentSettings } from '@/lib/templates';
import { attempt, useApp, useQuery } from '@/store';
import { t, tn } from '@/lib/i18n';

/**
 * Every template, refetched whenever the backend reports a change. `templates` is null until the
 * first load succeeds, so a failed load is never shown as an empty list.
 */
export function useAgentTemplates() {
  const { data, error, reload } = useQuery(() => api.get<AgentTemplate[]>('/agent-templates'), [], ['templates']);
  return { templates: data, error, reload };
}

/**
 * The agent settings shared by the agent form and the template editor. `source` is the data
 * source of the agent being edited; a template has none, since it can be used on either.
 */
function trailingNote(trails: boolean, allowed: boolean, staged: boolean): string {
  if (staged) return t('Not used: this agent exits in stages.');
  if (trails) return t('On, because this agent trails instead of taking profit.');
  if (allowed) return t('On: this agent can set, change and remove trailing stops.');
  return t('Off: this agent cannot set, change or remove trailing stops.');
}

/** `trailing` is false for an account whose exchange cannot hold a trailing stop: both trailing controls are then left out. `stages` is false for an account that cannot hold several trailing stops: the staged exit is then shown as not available yet. `ceilings` are the limits of the agent's account: each one stricter than the agent's own is named under its control, since it is the one that applies. `onEditCeilings` opens where the owner changes them. */
export function AgentSettingsFields<T extends AgentSettings>({ value, onChange, source, trailing = true, stages = true, ceilings, onEditCeilings }: Readonly<{ value: T; onChange(patch: Partial<AgentSettings>): void; source?: DataSource; trailing?: boolean; stages?: boolean; ceilings?: RiskSettings | null; onEditCeilings?(): void }>) {
  const setRisk = (patch: Partial<RiskSettings>) => onChange({ risk: { ...value.risk, ...patch } });
  const trails = value.risk.trailInsteadOfTakeProfit === true;
  const staged = stages ? value.risk.stagedTrailingExit : undefined;
  const tighter = tighterCeilings(value.risk, ceilings);
  const floor = higherConfidence(value.risk, ceilings);
  const number = (label: string, key: keyof RiskSettings) => (
    <Field label={label}>
      <Input type="number" step="any" min={0} value={value.risk[key] as number} onChange={(e) => setRisk({ [key]: Number(e.target.value) })} />
      {tighter[key] !== undefined && <span className="mt-1 block text-[11px] text-warn">{t("The account's ceiling applies: {ceiling}", { ceiling: tighter[key] })}</span>}
    </Field>
  );
  const replay = source === 'REPLAY';
  let newsHint = t('Headlines are unverified third-party text. They can be wrong or written to mislead an AI. Sources are in Settings.');
  if (replay) newsHint = t('Live data only: real headlines would not match the synthetic tape.');
  else if (!source) newsHint = `${t('Used only by agents on live data.')} ${newsHint}`;

  return (
    <>
      <div className="grid gap-3 sm:grid-cols-2">
        <Field label={t('Timeframe')}>
          <Select value={value.timeframe} onChange={(e) => onChange({ timeframe: e.target.value as Timeframe })}>{TIMEFRAMES.map((timeframe) => <option key={timeframe}>{timeframe}</option>)}</Select>
        </Field>
        <Field label={t('Schedule')} hint={replay ? t('Replay agents run on tape time, not wall time.') : undefined}>
          <Select value={value.intervalSec} onChange={(e) => onChange({ intervalSec: Number(e.target.value) })}>
            {intervalOptions(value.intervalSec).map((i) => <option key={i.value} value={i.value}>{i.label}</option>)}
          </Select>
        </Field>
        <div className="sm:col-span-2">
          <span className="mb-1 block text-xs font-semibold text-ink-2">{t('When the AI finds a trade')}</span>
          <Segmented
            label={t('Execution mode')}
            value={value.executionMode}
            onChange={(executionMode) => onChange({ executionMode })}
            options={[
              { value: 'SIGNAL', label: t('Suggest to me') },
              { value: 'AUTO', label: t('Trade automatically') },
            ]}
          />
          <span className="mt-1 block text-[11px] text-ink-3">
            {value.executionMode === 'SIGNAL' ? t('You see the entry, stop and target, and decide. Nothing is ordered until you accept.') : t('Approved orders are placed immediately, with no confirmation.')}
          </span>
        </div>
        <label className="flex items-start gap-2 text-xs text-ink-2 sm:col-span-2">
          <input type="checkbox" className="mt-0.5 accent-[var(--accent)]" disabled={replay} checked={value.useNews && !replay} onChange={(e) => onChange({ useNews: e.target.checked })} />
          <span>
            {t('Read recent news headlines')}
            <span className="block text-[11px] text-ink-3">{newsHint}</span>
          </span>
        </label>
        <label className="flex items-start gap-2 text-xs text-ink-2 sm:col-span-2">
          <input type="checkbox" className="mt-0.5 accent-[var(--accent)]" checked={value.learnFromTrades} onChange={(e) => onChange({ learnFromTrades: e.target.checked })} data-testid="learn-from-trades" />
          <span>
            {t('Learn from past trades')}
            <span className="block text-[11px] text-ink-3">
              {t("Shows the AI what its own last trades in each pair made after fees, and what a trade costs. It does not promise better results. Works on paper and OKX accounts; on Bybit and Binance, and on a pair two agents share, only the costs are shown.")}
            </span>
          </span>
        </label>
        <Field label={t('Strategy instructions')} className="sm:col-span-2" hint={t('Sent to the model as style guidance. It cannot override the risk engine. Each switch you turn on adds its own rules, so you need not write them here.')}>
          <Textarea value={value.strategy} onChange={(e) => onChange({ strategy: e.target.value })} placeholder={t('Trade pullbacks in the direction of the 1h trend...')} />
        </Field>
      </div>
      <div className="mt-4 mb-2 flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-sm font-semibold">{t('Risk limits')}</h3>
        {onEditCeilings && <Button size="sm" onClick={onEditCeilings}><SlidersHorizontal /> {t("Change the account's ceilings")}</Button>}
      </div>
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-3">
        {number(t('Max leverage (x)'), 'maxLeverage')}
        {number(t('Risk per trade (%)'), 'maxRiskPerTradePct')}
        {number(t('Max daily loss (%)'), 'maxDailyLossPct')}
        {number(t('Max open positions'), 'maxOpenPositions')}
        {number(t('Max quote age (s)'), 'maxQuoteAgeSec')}
        {number(t('Max notional (USDT)'), 'maxNotional')}
        <Field label={t('Min confidence (%)')} className="col-span-2 sm:col-span-3" hint={t("New positions only open when the model states at least this confidence. 0 is off. Closing and protecting a position are never held back. The model's confidence is its own, uncalibrated guess.")}>
          <Input
            type="number"
            step={5}
            min={0}
            max={100}
            value={Math.round((value.risk.minConfidence ?? 0) * 100)}
            onChange={(e) => setRisk({ minConfidence: Math.min(100, Math.max(0, Number(e.target.value) || 0)) / 100 })}
          />
          {floor !== undefined && <span className="mt-1 block text-[11px] text-warn">{t("The account's minimum applies: {minimum}%", { minimum: Math.round(floor * 100) })}</span>}
        </Field>
      </div>
      <label className="mt-3 flex items-center gap-2 text-xs text-ink-2">
        <input type="checkbox" checked={value.risk.requireStopLoss} onChange={(e) => setRisk({ requireStopLoss: e.target.checked })} className="accent-[var(--accent)]" /> {t('Require a stop loss on new positions')}
      </label>
      {ceilings?.requireStopLoss && !value.risk.requireStopLoss && <p className="mt-1 ml-5 text-[11px] text-warn">{t('The account always requires a stop loss.')}</p>}
      {trailing && <label className="mt-2 flex items-start gap-2 text-xs text-ink-2">
        <input
          type="checkbox"
          checked={!staged && (value.allowTrailingStop || trails)}
          disabled={trails || !!staged}
          onChange={(e) => onChange({ allowTrailingStop: e.target.checked })}
          className="mt-0.5 accent-[var(--accent)]"
        />
        <span>
          {t('Allow trailing stops')}
          <span className="block text-[11px] text-ink-3">{trailingNote(trails, value.allowTrailingStop, !!staged)}</span>
        </span>
      </label>}
      {trailing && <label className="mt-2 flex items-start gap-2 text-xs text-ink-2">
        <input
          type="checkbox"
          checked={trails}
          onChange={(e) => onChange(withTrailInstead(value, e.target.checked))}
          className="mt-0.5 accent-[var(--accent)]"
          data-testid="trail-instead"
        />
        <span>
          {t('Trail instead of take profit')}
          <span className="block text-[11px] text-ink-3">
            {t('New positions carry no take profit. Each needs a trailing stop with an activation price, so it only starts following the price once the trade is in profit. A stop loss stays required. Positions that already have a take profit keep it.')}
          </span>
        </span>
      </label>}
      <label className="mt-2 flex items-start gap-2 text-xs text-ink-2">
        <input
          type="checkbox"
          checked={!!staged}
          disabled={!stages}
          onChange={(e) => onChange(withStagedExit(value, e.target.checked))}
          className="mt-0.5 accent-[var(--accent)]"
          data-testid="staged-exit"
        />
        <span>
          {t('Staged trailing exit')}
          <span className="block text-[11px] text-ink-3">
            {t('Closes in stages with several trailing stops. It changes how wins and losses are spread and does not promise better results.')}{' '}
            {stages ? t('New positions carry no take profit, and the fixed stop is set just behind the first stage.') : t('Works only on paper and OKX accounts for now. OKX needs an up-to-date plugin: see Settings > Exchanges.')}
          </span>
        </span>
      </label>
      {staged && (
        <div className="mt-2 ml-5 flex flex-wrap items-center gap-2">
          <Segmented
            label={t('Number of stages')}
            value={staged.exact ? 'EXACT' : 'UP_TO'}
            onChange={(mode) => setRisk({ stagedTrailingExit: { ...staged, exact: mode === 'EXACT' } })}
            options={[
              { value: 'EXACT', label: t('Exactly') },
              { value: 'UP_TO', label: t('The agent picks, up to') },
            ]}
          />
          <Select aria-label={t('Stages')} className="w-20" data-testid="staged-count" value={staged.count} onChange={(e) => setRisk({ stagedTrailingExit: { ...staged, count: Number(e.target.value) } })}>
            {Array.from({ length: MAX_TRAILING_STAGES }, (_, i) => <option key={i + 1} value={i + 1}>{i + 1}</option>)}
          </Select>
        </div>
      )}
    </>
  );
}

const BLANK: AgentTemplateFields = {
  name: '',
  description: '',
  strategy: '',
  timeframe: '15m',
  intervalSec: 900,
  executionMode: 'SIGNAL',
  risk: DEFAULT_RISK_SETTINGS,
  useNews: false,
  allowTrailingStop: false,
  learnFromTrades: false,
  riskLevel: null,
};

const RISK_LEVEL_TONES: Record<RiskLevel, Tone> = { LOW: 'neutral', MEDIUM: 'warn', HIGH: 'down' };

/** Creates a template (no `id`) or saves changes to a user template. */
function TemplateEditor({ id, initial, onClose }: Readonly<{ id?: string; initial: AgentTemplateFields; onClose(): void }>) {
  const [form, setForm] = useState<AgentTemplateFields>(initial);
  const set = (patch: Partial<AgentTemplateFields>) => setForm((f) => ({ ...f, ...patch }));
  const [saving, setSaving] = useState(false);
  // Cancelling unmounts this editor; a save still in flight must not then close the next one.
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const save = async () => {
    if (saving) return;
    setSaving(true);
    const body = templateBody(form);
    const done = await attempt(() => (id ? api.put(`/agent-templates/${id}`, body) : api.post('/agent-templates', body)));
    if (!mounted.current) return;
    setSaving(false);
    if (done) onClose();
  };
  return (
    <Dialog open onOpenChange={onClose} title={id ? t('Edit {name}', { name: initial.name }) : t('New template')} description={t('A template only pre-fills the new-agent form. Limits are checked again when the agent is created and on every order.')} wide>
      <div className="mb-3 grid gap-3 sm:grid-cols-2">
        <Field label={t('Template name')}><Input value={form.name} maxLength={60} onChange={(e) => set({ name: e.target.value })} placeholder={t('My breakout setup')} /></Field>
        <Field label={t('Description')}><Input value={form.description} maxLength={300} onChange={(e) => set({ description: e.target.value })} placeholder={t('Optional')} /></Field>
        <Field label={t('Risk level')} hint={t('A label to choose by. It changes no limit: the risk limits below do that.')}>
          <Select value={form.riskLevel ?? ''} onChange={(e) => set({ riskLevel: (e.target.value || null) as RiskLevel | null })}>
            <option value="">{t('Not set')}</option>
            {RISK_LEVELS.map((level) => <option key={level} value={level}>{riskLevelLabel(level)}</option>)}
          </Select>
        </Field>
      </div>
      <AgentSettingsFields value={form} onChange={set} />
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onClose}>{t('Cancel')}</Button>
        <Button variant="primary" disabled={saving || !form.name.trim()} onClick={save}>{id ? t('Save template') : t('Create template')}</Button>
      </div>
    </Dialog>
  );
}

/**
 * Reads an export from a file or pasted text and creates each template through the normal
 * template route, so the backend validates every field. An imported template is still only a
 * form pre-fill, but its strategy text is sent to the model, so the dialog asks for a review.
 */
function ImportDialog({ existing, onClose }: Readonly<{ existing: AgentTemplate[]; onClose(): void }>) {
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  // A slow read of an earlier pick must not replace the text of a later one.
  const selection = useRef(0);
  const [loading, setLoading] = useState(false);
  const pick = async (file: File | undefined) => {
    const mine = ++selection.current;
    if (!file) {
      setLoading(false);
      return;
    }
    setLoading(true);
    const content = await attempt(() => file.text());
    if (mine !== selection.current || !mounted.current) return;
    setLoading(false);
    if (content !== undefined) setText(content);
  };
  // Typing supersedes any file still being read.
  const edit = (value: string) => {
    selection.current++;
    setLoading(false);
    setText(value);
  };
  const run = async () => {
    if (busy || loading) return;
    const parsed = await attempt(() => importNames(parseTemplateFile(text), existing));
    if (!parsed) return;
    setBusy(true);
    let imported = 0;
    const failures: string[] = [];
    const failed: AgentTemplateFields[] = [];
    let cancelled = 0;
    // One at a time, so a refused template leaves the others in and the report can name it.
    for (const [index, fields] of parsed.entries()) {
      // Closing the dialog cancels: the request in flight finishes, but no further one starts.
      if (!mounted.current) {
        cancelled = parsed.length - index;
        break;
      }
      try {
        await api.post('/agent-templates', fields);
        imported++;
      } catch (error) {
        failures.push(`${fields.name || t('Unnamed')}: ${(error as Error).message}`);
        failed.push(fields);
      }
    }
    const toast = useApp.getState().toast;
    if (imported) toast('info', tn('Imported {n} template', 'Imported {n} templates', imported));
    if (failures.length) toast('error', importReport(failures));
    if (cancelled) toast('warn', tn('Import cancelled: {n} template not imported', 'Import cancelled: {n} templates not imported', cancelled));
    if (!mounted.current) return;
    setBusy(false);
    if (!failed.length) onClose();
    // Only the refused templates stay, so a corrected retry does not import the others twice.
    else setText(exportTemplates(failed));
  };
  return (
    <Dialog open onOpenChange={onClose} title={t('Import templates')} description={t('Pick an exported .json file or paste its text. Names that already exist get a copy suffix.')} wide>
      <label className="mb-2 flex items-center gap-2 text-xs text-ink-2">
        <span className="font-semibold">{t('File')}</span>
        <input type="file" accept="application/json,.json" aria-label={t('Template file')} disabled={busy} onChange={(e) => void pick(e.target.files?.[0])} className="text-xs" />
      </label>
      <Textarea aria-label={t('Template export text')} value={text} readOnly={busy} onChange={(e) => edit(e.target.value)} placeholder={t('Paste an exported template file here')} className="h-48 font-mono text-[11px]" />
      <p className="mt-2 rounded-md bg-warn-soft px-3 py-2 text-xs text-warn">
        {t('Only import files you trust, and review each template before using it. Strategy text is sent to the AI model, and an imported template may use Trade automatically. Every order is still limited by the risk checks.')}
      </p>
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onClose}>{t('Cancel')}</Button>
        <Button variant="primary" disabled={busy || loading || !text.trim()} onClick={run}><FileUp /> {t('Import')}</Button>
      </div>
    </Dialog>
  );
}

type Editing = { id?: string; initial: AgentTemplateFields } | null;
type Panel = { kind: 'export'; text: string; count: number } | { kind: 'import' } | null;

/** Lists every template with create, edit, duplicate, delete, export, import and restore-built-ins. */
export function TemplatesDialog({ onClose }: Readonly<{ onClose(): void }>) {
  const { templates: loaded, error, reload } = useAgentTemplates();
  const templates = loaded ?? [];
  const [editing, setEditing] = useState<Editing>(null);
  const [panel, setPanel] = useState<Panel>(null);
  const exportList = (list: AgentTemplate[]) =>
    void attempt(() => setPanel({ kind: 'export', text: exportTemplates(list), count: list.length }));
  const mine = templates.filter((t) => !t.builtIn);

  if (editing) return <TemplateEditor id={editing.id} initial={editing.initial} onClose={() => setEditing(null)} />;
  if (panel?.kind === 'export') {
    return (
      <ExportDialog
        title={t('Export templates')}
        description={tn('{n} template. Import this on another MochiPrep. It holds no keys or account details.', '{n} templates. Import this on another MochiPrep. It holds no keys or account details.', panel.count)}
        label={t('Template export')}
        text={panel.text}
        filename="mochiprep-agent-templates.json"
        mime="application/json"
        copied={t('Copied the template export')}
        onClose={() => setPanel(null)}
      />
    );
  }
  if (panel?.kind === 'import') return <ImportDialog existing={templates} onClose={() => setPanel(null)} />;

  return (
    <Dialog open onOpenChange={onClose} title={t('Agent templates')} description={t('Pick one when creating an agent to pre-fill its settings. Built-ins are read-only: duplicate one to change it.')} wide>
      <ul className="max-h-[60vh] space-y-2 overflow-y-auto">
        {templates.map((template) => (
          <li key={template.id} className="flex items-start gap-3 rounded-md border border-line px-3 py-2" data-testid="template-row">
            <span className="min-w-0 flex-1">
              <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
                <span className="max-w-full truncate text-sm font-semibold">{template.name}</span>
                {template.riskLevel && <Badge tone={RISK_LEVEL_TONES[template.riskLevel]}>{riskLevelLabel(template.riskLevel)}</Badge>}
                {template.builtIn && <Badge>{t('Built-in')}</Badge>}
                <Badge tone={template.executionMode === 'AUTO' ? 'accent' : 'info'}>{template.executionMode === 'AUTO' ? t('Auto') : t('Suggest')}</Badge>
              </span>
              {template.description && <span className="block text-xs text-ink-3">{template.description}</span>}
              <span className="block text-[11px] text-ink-3">{t('{timeframe} · max {maxLeverage}x · {maxRiskPerTradePct}% per trade · {maxDailyLossPct}% daily loss', { timeframe: template.timeframe, maxLeverage: template.risk.maxLeverage, maxRiskPerTradePct: template.risk.maxRiskPerTradePct, maxDailyLossPct: template.risk.maxDailyLossPct })}</span>
            </span>
            <span className="flex gap-1">
              {!template.builtIn && <Button size="icon" variant="ghost" aria-label={t('Edit {name}', { name: template.name })} onClick={() => setEditing({ id: template.id, initial: templateBody(template) })}><Pencil /></Button>}
              <Button size="icon" variant="ghost" aria-label={t('Duplicate {name}', { name: template.name })} onClick={() => setEditing({ initial: duplicateTemplate(template, templates) })}><Copy /></Button>
              <Button size="icon" variant="ghost" aria-label={t('Export {name}', { name: template.name })} onClick={() => exportList([template])}><FileDown /></Button>
              <Button size="icon" variant="ghost" aria-label={t('Delete {name}', { name: template.name })} onClick={() => attempt(() => api.del(`/agent-templates/${template.id}`))}><Trash2 /></Button>
            </span>
          </li>
        ))}
        {error && (
          <li className="flex flex-col items-center gap-2 py-6 text-center text-[13px] text-down" role="alert">
            {t('Templates could not be loaded: {error}', { error })}
            <Button size="sm" onClick={reload}>{t('Retry')}</Button>
          </li>
        )}
        {!loaded && !error && <li className="py-6 text-center text-[13px] text-ink-3">{t('Loading templates...')}</li>}
        {loaded?.length === 0 && <li className="py-6 text-center text-[13px] text-ink-3">{t('No templates. Create one or restore the built-ins.')}</li>}
      </ul>
      <div className="mt-4 flex flex-wrap justify-end gap-2">
        <Button onClick={() => attempt(() => api.post('/agent-templates/restore-builtins'))} title={t('Show the built-in templates you deleted again')}><RotateCcw /> {t('Restore built-ins')}</Button>
        {/* Needs the loaded list to rename imports that clash with existing names. */}
        <Button disabled={!loaded} onClick={() => setPanel({ kind: 'import' })}><FileUp /> {t('Import')}</Button>
        <Button disabled={mine.length === 0} onClick={() => exportList(mine)} title={t('Export every template you created')}><FileDown /> {t('Export mine')}</Button>
        <Button variant="primary" onClick={() => setEditing({ initial: BLANK })}><Plus /> {t('New template')}</Button>
      </div>
    </Dialog>
  );
}
