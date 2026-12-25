import { LayoutTemplate, Pause, Pencil, Play, Plus, ScanSearch, Square, StepForward, Trash2 } from 'lucide-react';
import { useEffect, useState } from 'react';
import { DEFAULT_RISK_SETTINGS, type Agent, type AgentStatus, type AgentTemplate, type AutoPairsSettings, type DecisionRecord, type ExchangePluginList, type PairScan, type SymbolId } from '@mochiprep/shared';
import { AgentSettingsFields, TemplatesDialog, useAgentTemplates } from '@/components/AgentTemplates';
import { AgentMessage } from '@/components/AgentMessage';
import { AgentPairs } from '@/components/AgentPairs';
import { CeilingsDialog } from '@/components/CeilingsDialog';
import { ArmDialog } from '@/components/ExchangeCard';
import { AgentEntryList, ScanDetail } from '@/components/PairScans';
import { Mochi, type MochiMood } from '@/components/Mochi';
import { PageTitle } from '@/components/Shell';
import { DecisionDetail, GroupedAccountOptions, VenueBadge } from '@/components/trading';
import { Badge, Button, Card, CardHeader, Dialog, EmptyState, Field, Input, Select, type Tone } from '@/components/ui';
import { api } from '@/lib/api';
import { agentEntries, autoSettings, entryId, noAuto, pairsLabel } from '@/lib/auto-pairs';
import { money, pct, pnlClass } from '@/lib/format';
import { missesItsStages, settingsFromTemplate, templateOption, withStagedExit, type AgentSettings } from '@/lib/templates';
import { returnPct } from '@/lib/returns';
import { cn } from '@/lib/utils';
import { exchangeName, exchangeNames, isLiveVenue, stopAfterFillNote, supportsTrailingStages, supportsTrailingStop, untriedStagesNote } from '@/lib/venue';
import { attempt, firstPair, marketExchangeOf, useApp, useDateTime, useExchangeSymbols, useAssetKinds, usePairListsQuery, useReplayedExchanges, useReplayedSymbols, usePendingInstruments, useQuery, useSourceAccounts, useSymbols, type AccountView } from '@/store';
import { msg, t } from '@/lib/i18n';

const STATUS: Record<AgentStatus, { tone: Tone; mood: MochiMood; label: string }> = {
  IDLE: { tone: 'neutral', mood: 'sleeping', label: msg('Idle') },
  ANALYZING: { tone: 'info', mood: 'thinking', label: msg('Analyzing') },
  WAITING: { tone: 'up', mood: 'thinking', label: msg('Waiting') },
  EXECUTING: { tone: 'accent', mood: 'happy', label: msg('Executing') },
  PAUSED: { tone: 'warn', mood: 'sleeping', label: msg('Paused') },
  ERROR: { tone: 'down', mood: 'confused', label: msg('Error') },
};

type Form = AgentSettings & {
  name: string;
  providerId: string;
  model: string;
  /** The owner's own choice. It waits here, unused, while AUTO is on. */
  symbols: SymbolId[];
  auto: boolean;
  autoPairs: AutoPairsSettings;
  accountId: string;
};

function AgentDialog({ agent, onClose }: { agent: Agent | null; onClose(): void }) {
  return (
    <Dialog open onOpenChange={onClose} title={agent ? t('Edit {name}', { name: agent.name }) : t('New AI agent')} description={t('Changes apply from the next cycle.')} wide>
      <AgentForm agent={agent} onClose={onClose} />
    </Dialog>
  );
}

/** The dialog's inputs and buttons, without the dialog around them. */
export function AgentForm({ agent, onClose }: { agent: Agent | null; onClose(): void }) {
  const providers = useApp((s) => s.providers);
  const source = useApp((s) => s.source);
  const accounts = useSourceAccounts();
  const sharedSymbols = useSymbols();
  const [form, setForm] = useState<Form>(
    agent ? { ...agent, learnFromTrades: agent.learnFromTrades === true, auto: !!agent.autoPairs, autoPairs: autoSettings(agent) } : {
      name: '',
      providerId: providers.find((p) => p.kind !== 'MOCK')?.id ?? '',
      model: providers.find((p) => p.kind !== 'MOCK')?.defaultModel ?? '',
      symbols: [firstPair(sharedSymbols)],
      auto: false,
      autoPairs: autoSettings(null),
      timeframe: '15m',
      strategy: '',
      accountId: 'NEW',
      risk: DEFAULT_RISK_SETTINGS,
      intervalSec: 900,
      executionMode: 'SIGNAL',
      useNews: source === 'LIVE',
      allowTrailingStop: false,
      learnFromTrades: false,
    },
  );
  const set = (patch: Partial<Form>) => setForm((f) => ({ ...f, ...patch }));
  const { templates: loadedTemplates, error: templatesError, reload: reloadTemplates } = useAgentTemplates();
  const templates = loadedTemplates ?? [];
  // Kept as it was picked: the list is read again when another tab edits or deletes the template.
  const [picked, setPicked] = useState<AgentTemplate>();
  // Only copies values into the form: the agent is still validated on save and every order still
  // meets the risk engine, so a template can never loosen a limit on its own.
  const applyTemplate = (id: string) => {
    const template = templates.find((t) => t.id === id);
    setPicked(template);
    // News is live-only, as for a blank form: the replay tape is synthetic.
    if (template) set({ ...settingsFromTemplate(template), useNews: template.useNews && source === 'LIVE' });
  };
  const provider = providers.find((p) => p.id === form.providerId);
  const selectedAccount = accounts.find((a) => a.id === form.accountId);
  const exchangeAccount = useApp((s) => s.exchange.find((e) => e.accountId === form.accountId));
  const [limiting, setLimiting] = useState(false);
  // A Bybit account trades only what Bybit lists, from its own instruments route.
  // `NEW:bybit` makes the new paper account on Bybit; plain `NEW` on OKX.
  const newOn = form.accountId.startsWith('NEW:') ? form.accountId.slice(4) : undefined;
  const { data: pairLists, error: listsError, reload: reloadLists } = usePairListsQuery();
  // On the replay, new accounts go to the exchanges whose pairs it plays now.
  const replayedExchanges = useReplayedExchanges();
  const accountExchange = newOn ?? marketExchangeOf(selectedAccount);
  const paper = !selectedAccount || selectedAccount.venue === 'PAPER';
  // An AUTO agent that stays on its account keeps AUTO also while its exchange cannot be scanned.
  const keepsAuto = !!agent?.autoPairs && form.accountId === agent.accountId;
  const noAutoHere = keepsAuto ? null : noAuto({ venue: selectedAccount?.venue ?? 'PAPER', marketExchange: accountExchange }, source, pairLists);
  const [autoOff, setAutoOff] = useState<string | null>(null);
  // Reading its contracts starts the exchange's market data, so its pairs can be picked before the account exists.
  const { error: newOnError } = useQuery(() => (newOn ? api.get(`/instruments/available?exchange=${newOn}`) : Promise.resolve(null)), [newOn]);
  const listedSymbols = useExchangeSymbols(accountExchange);
  // On the replay, an account on another exchange has the pairs the replay plays there.
  const replayedSymbols = useReplayedSymbols(accountExchange);
  const exchangeSymbols = replayedSymbols ?? listedSymbols;
  const kindOf = useAssetKinds(accountExchange);
  const { pending } = usePendingInstruments(accountExchange);
  // Until the exchange's list is known the picked pairs stay as they are, so they can still be seen and removed.
  const symbols = accountExchange ? (exchangeSymbols ?? form.symbols) : sharedSymbols;
  // The core refuses trailing stops on an exchange whose plugin cannot hold one.
  const { data: plugins } = useQuery(() => api.get<ExchangePluginList>('/exchange-plugins'), [], ['exchange']);
  const canTrail = supportsTrailingStop(selectedAccount?.venue ?? 'PAPER', plugins);
  const canStage = supportsTrailingStages(selectedAccount?.venue ?? 'PAPER', plugins);
  const stopGap = stopAfterFillNote(selectedAccount?.venue ?? 'PAPER', plugins);
  const untried = canStage && form.risk.stagedTrailingExit ? untriedStagesNote(selectedAccount?.venue ?? 'PAPER') : null;
  // The setting is taken out of the form below, so a save for any other reason would drop it unseen.
  const stagesDropped = !canStage && !!agent?.risk.stagedTrailingExit;
  const stagesMissing = missesItsStages(picked, form);
  const [dropped, setDropped] = useState<SymbolId[]>([]);
  // Switching to such an account drops the picked pairs it does not list, so the save is not refused for them. The owner is told which.
  useEffect(() => {
    if (!exchangeSymbols) return;
    const gone = form.symbols.filter((s) => !exchangeSymbols.includes(s));
    if (gone.length === 0) return;
    setDropped(gone);
    setForm((f) => {
      const kept = f.symbols.filter((s) => exchangeSymbols.includes(s));
      return { ...f, symbols: kept.length > 0 ? kept : exchangeSymbols.slice(0, 1) };
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [exchangeSymbols]);
  // A pair removed while the form is open would be refused on save, after the new account was
  // made. The agent's own saved pairs stay: they cannot be removed, only be out of view here.
  useEffect(() => {
    if (accountExchange) return;
    const usable = (s: SymbolId) => sharedSymbols.includes(s) || agent?.symbols.includes(s);
    setForm((f) => {
      if (f.symbols.every(usable)) return f;
      const kept = f.symbols.filter(usable);
      return { ...f, symbols: kept.length > 0 ? kept : [firstPair(sharedSymbols)] };
    });
  }, [accountExchange, sharedSymbols, agent]);
  // Nor may AUTO follow the agent to an account it does not work on. The owner is told why it is off.
  const whyNoAuto = noAutoHere?.text;
  useEffect(() => {
    if (!whyNoAuto || !form.auto) return;
    setForm((f) => ({ ...f, auto: false }));
    setAutoOff(whyNoAuto);
  }, [whyNoAuto, form.auto]);
  // Switching to such an account also turns trailing stops off, so the agent never asks for one.
  useEffect(() => {
    if (canTrail) return;
    setForm((f) => (f.allowTrailingStop || f.risk.trailInsteadOfTakeProfit ? { ...f, allowTrailingStop: false, risk: { ...f.risk, trailInsteadOfTakeProfit: false } } : f));
  }, [canTrail]);
  // Nor a staged exit where the account cannot hold one. A template picked later can bring it back, so it is watched too.
  const { stagedTrailingExit } = form.risk;
  useEffect(() => {
    if (!canStage && stagedTrailingExit) setForm((f) => ({ ...f, ...withStagedExit(f, false) }));
  }, [canStage, stagedTrailingExit]);

  // A new account on another exchange is made before the agent: only once its pairs are known and
  // picked, so a refused agent never leaves an account behind. With AUTO it has none yet, and what
  // counts is that its exchange can be scanned.
  const pairsReady = form.auto
    ? keepsAuto || (!!pairLists && !noAutoHere)
    : form.symbols.length > 0 && (!newOn || (!!exchangeSymbols && form.symbols.every((s) => exchangeSymbols.includes(s))));

  const save = async () => {
    const done = await attempt(async () => {
      let accountId = form.accountId;
      if (accountId.startsWith('NEW')) {
        const created = await api.post<AccountView>('/accounts', { name: `${form.name} account`, source, initialBalance: '10000', ...(newOn ? { exchange: newOn } : {}) });
        accountId = created.id;
      }
      const body = { ...form, accountId };
      const fields = { name: body.name, providerId: body.providerId, model: body.model, ...(body.auto ? { symbols: [], autoPairs: body.autoPairs } : { symbols: body.symbols }), timeframe: body.timeframe, strategy: body.strategy, accountId, risk: canTrail ? body.risk : { ...body.risk, trailInsteadOfTakeProfit: false }, intervalSec: body.intervalSec, executionMode: body.executionMode, useNews: body.useNews, allowTrailingStop: canTrail && body.allowTrailingStop, learnFromTrades: body.learnFromTrades };
      return agent ? api.put(`/agents/${agent.id}`, fields) : api.post('/agents', fields);
    });
    if (done) {
      void useApp.getState().refresh(['accounts', 'agents', 'arena']);
      onClose();
    }
  };

  return (
    <>
      <div className="grid gap-3 sm:grid-cols-2">
        {!agent && (
          <div className="sm:col-span-2">
            <Field label={t('Start from template')} hint={t('Fills in the settings below; you can still change any of them.')}>
              <Select value={picked?.id ?? ''} onChange={(e) => applyTemplate(e.target.value)}>
                <option value="">{t('No template')}</option>
                {templates.map((template) => <option key={template.id} value={template.id}>{templateOption(template)}</option>)}
              </Select>
            </Field>
            {templatesError && (
              <p className="mt-1 flex items-center gap-2 text-[11px] text-down" role="alert">
                {t('Templates could not be loaded: {error}', { error: templatesError })}
                <Button size="sm" onClick={reloadTemplates}>{t('Retry')}</Button>
              </p>
            )}
          </div>
        )}
        <Field label={t('Name')}><Input value={form.name} onChange={(e) => set({ name: e.target.value })} placeholder={t('Careful Kinako')} /></Field>
        <Field label={t('AI provider')}>
          <Select value={form.providerId} onChange={(e) => {
            const next = providers.find((p) => p.id === e.target.value);
            set({ providerId: e.target.value, model: next?.defaultModel ?? '' });
          }}>
            {providers.map((p) => <option key={p.id} value={p.id} disabled={p.kind === 'MOCK'}>{p.name}{p.requiresKey && !p.hasKey ? ` (${t('key needed')})` : ''}</option>)}
          </Select>
        </Field>
        <Field label={t('Model')}>
          <Input value={form.model} onChange={(e) => set({ model: e.target.value })} />
        </Field>
        <Field label={t('Paper account')}>
          <Select value={form.accountId} onChange={(e) => set({ accountId: e.target.value })}>
            {!agent && <option value="NEW">{t('Create a new 10,000 USDT account')}</option>}
            {!agent && pairLists?.filter((l) => l.exchange !== 'okx' && (source === 'LIVE' || replayedExchanges.includes(l.exchange))).map((l) => (
              <option key={l.exchange} value={`NEW:${l.exchange}`}>{t('Create a new 10,000 USDT account on {name}', { name: l.name })}</option>
            ))}
            <GroupedAccountOptions accounts={accounts} />
          </Select>
        </Field>
        <div className="sm:col-span-2">
          <AgentPairs
            auto={form.auto}
            onAuto={(auto) => { set({ auto }); setAutoOff(null); }}
            blocked={whyNoAuto}
            options={symbols}
            symbols={form.symbols}
            onSymbols={(next) => set({ symbols: next })}
            kindOf={kindOf}
            exchange={accountExchange ?? 'okx'}
            own={pairLists?.find((l) => l.exchange === (accountExchange ?? 'okx'))?.symbols}
            value={form.autoPairs}
            onChange={(next) => set({ autoPairs: next })}
          />
          {autoOff && <output className="mt-1 block text-[11px] text-warn" data-testid="auto-off">{t('AUTO is off: {reason}', { reason: autoOff })}</output>}
          {!autoOff && noAutoHere?.fixable && <span className="mt-1 block text-[11px] text-warn" data-testid="auto-needs-plugin">{noAutoHere.text}</span>}
          {form.auto && !pairLists && listsError && (
            <span className="mt-1 block text-[11px] text-down" role="alert">{listsError} <Button size="sm" onClick={reloadLists}>{t('Retry')}</Button></span>
          )}
          <span className="mt-1 block text-[11px] text-ink-3">
            {form.auto ? t('Each look is one more AI call. If nothing suits, the agent opens nothing.') : t('One AI call decides every picked pair each cycle; each pair still meets the risk engine on its own.')}{' '}
            {source === 'LIVE' && t('This agent trades on {name}: its pairs, prices and contract rules.', { name: exchangeName(accountExchange ?? 'okx') })}{' '}
            {source === 'REPLAY' && accountExchange && t('These are the replay\'s {name} pairs. Choose others in its replay data.', { name: exchangeName(accountExchange) })}
            {source === 'LIVE' && accountExchange && !form.auto && t('Add more {name} pairs in Settings.', { name: exchangeName(accountExchange) })}
            {!accountExchange && !form.auto && (source === 'REPLAY' ? t('These are the pairs on the replay. Choose others in its replay data.') : t('Add more pairs in Settings.'))}
          </span>
          {accountExchange && paper && !exchangeSymbols && Object.keys(pending).length > 0 && (
            <output className="mt-1 block text-[11px] text-warn" data-testid="pairs-need-brackets">
              {t('{name} tells its leverage limits only to a connected account. Connect a {name} account once in Settings to trade its pairs on paper.', { name: exchangeName(accountExchange) })}
            </output>
          )}
          {newOnError && <span className="mt-1 block text-[11px] text-down" role="alert">{newOnError}</span>}
          {accountExchange && !paper && !exchangeSymbols && (
            <span className="mt-1 block text-[11px] text-ink-3" role="status" data-testid="pairs-unknown">
              {t("{accountExchange}'s pair list is not known yet, so the picked pairs are kept. It fills in once the account has connected; the server checks them when you save.", { accountExchange: exchangeName(accountExchange) })}
            </span>
          )}
          {dropped.length > 0 && !form.auto && (
            <span className="mt-1 block text-[11px] text-warn" role="status" data-testid="dropped-pairs">
              {t('Removed pairs {exchange} does not list: {pairs}.', { exchange: accountExchange ? exchangeName(accountExchange) : t('the exchange'), pairs: dropped.join(', ') })}
            </span>
          )}
        </div>
      </div>
      <div className="mt-3">
        <AgentSettingsFields value={form} onChange={set} source={source} trailing={canTrail} stages={canStage} ceilings={selectedAccount?.liveLimits} onEditCeilings={exchangeAccount && (() => setLimiting(true))} />
      </div>
      {limiting && exchangeAccount && <CeilingsDialog status={exchangeAccount} onClose={() => setLimiting(false)} />}
      {stopGap && <p className="mt-3 rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn" data-testid="stop-gap-note">{stopGap}</p>}
      {stagesDropped && <p className="mt-3 rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn" data-testid="stages-dropped">{t('This agent exits in stages, which this account cannot do now. Saving turns that off.')}</p>}
      {stagesMissing && <p className="mt-3 rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn" data-testid="stages-missing">{t("This template's instructions are for an agent that exits in stages, which is off here, so its trades may be refused. Turn on Staged trailing exit, or pick another template.")}</p>}
      {untried && <p className="mt-3 rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn" data-testid="untried-stages">{untried}</p>}
      {isLiveVenue(selectedAccount?.venue) && form.executionMode === 'AUTO' && (
        <p className="mt-3 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down">
          {t("This agent will place real orders on its own while running. The account's limits in Settings cap everything above.")}
        </p>
      )}
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onClose}>{t('Cancel')}</Button>
        <Button variant="primary" disabled={!form.name.trim() || !form.model.trim() || !pairsReady} onClick={save}>{agent ? t('Save') : t('Create agent')}</Button>
      </div>
    </>
  );
}

export function AgentCard({ agent, selected, onSelect, onEdit }: { agent: Agent; selected: boolean; onSelect(): void; onEdit(): void }) {
  const dateTime = useDateTime();
  const account = useApp((s) => s.accounts.find((a) => a.id === agent.accountId));
  const provider = useApp((s) => s.providers.find((p) => p.id === agent.providerId));
  const exchange = useApp((s) => s.exchange.find((e) => e.accountId === agent.accountId));
  const [busy, setBusy] = useState(false);
  // An Auto agent on a real account trades only while it is armed, so starting one arms first.
  const [pendingArm, setPendingArm] = useState<{ reason: string; run(): void } | null>(null);
  const needsArm = agent.executionMode === 'AUTO' && isLiveVenue(account?.venue) && exchange?.connected === true && !exchange.armed;
  const armFirst = (reason: string, run: () => void) => (needsArm ? setPendingArm({ reason, run }) : run());
  const status = STATUS[agent.status];
  const pairs = pairsLabel(agent);
  const equity = Number(account?.balance.equity ?? 0);
  const change = account ? returnPct([account]) : Number.NaN;

  const act = (path: string) => attempt(() => api.post(`/agents/${agent.id}/${path}`));
  const cycle = async (path: 'analyze' | 'run') => {
    setBusy(true);
    await attempt(() => api.post<DecisionRecord>(`/agents/${agent.id}/${path}`));
    setBusy(false);
    onSelect();
  };

  return (
    <Card className={cn('p-4 transition-colors', selected && 'border-accent')} data-testid="agent-card">
      <button type="button" className="flex w-full items-center gap-3 text-left" onClick={onSelect} aria-pressed={selected}>
        <Mochi mood={status.mood} size={48} />
        <span className="min-w-0 flex-1">
          <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span className="max-w-full truncate text-[13px] font-semibold">{agent.name}</span>
            <Badge tone={status.tone} data-testid="agent-status">{t(status.label)}</Badge>
            {account && account.venue !== 'PAPER' && <VenueBadge venue={account.venue} />}
            <Badge tone={agent.executionMode === 'AUTO' ? 'accent' : 'info'} data-testid="agent-mode">{agent.executionMode === 'AUTO' ? t('Auto') : t('Suggest')}</Badge>
            {agent.useNews && <Badge data-testid="agent-news">{t('News')}</Badge>}
          </span>
          <span className="mt-0.5 block truncate text-xs text-ink-3">{provider?.name} · {agent.model}</span>
          <span className="block truncate text-xs text-ink-3" title={pairs.title}>{pairs.text} · {agent.timeframe} · {t('every {interval}', { interval: agent.intervalSec >= 60 ? `${agent.intervalSec / 60}m` : `${agent.intervalSec}s` })}</span>
        </span>
        <span className="text-right">
          <span className="num block text-sm font-semibold">{money(equity)}</span>
          <span className={cn('num block text-xs', pnlClass(change))}>{pct(change)}</span>
        </span>
      </button>
      {agent.statusDetail && <p className="mt-2 rounded-md bg-warn-soft px-2.5 py-1.5 text-xs wrap-anywhere text-warn">{agent.statusDetail}</p>}
      {agent.autoPairs?.problem && !agent.statusDetail && (
        <p className="mt-2 rounded-md bg-warn-soft px-2.5 py-1.5 text-xs wrap-anywhere text-warn" data-testid="scan-problem">{t('Could not choose pairs: {problem}', { problem: agent.autoPairs.problem })}</p>
      )}
      {needsArm && !agent.statusDetail && (
        <p className="mt-2 rounded-md bg-down-soft px-2.5 py-1.5 text-xs font-semibold text-down" data-testid="agent-needs-arm">
          {t('{name} is not armed. Starting this agent asks you to arm it.', { name: account?.name })}
        </p>
      )}
      {pendingArm && exchange && <ArmDialog status={exchange} reason={pendingArm.reason} onArmed={pendingArm.run} onClose={() => setPendingArm(null)} />}
      <p className="mt-2 text-[11px] text-ink-3">{t('Last run {time}', { time: dateTime(agent.lastRunAt) })}{agent.nextRunAt ? ` · ${t('next {time}', { time: dateTime(agent.nextRunAt) })}` : ''}</p>
      <div className="mt-3 flex flex-wrap gap-1.5">
        {agent.running ? (
          <>
            <Button size="sm" onClick={() => act('pause')}><Pause /> {t('Pause')}</Button>
            <Button size="sm" onClick={() => act('stop')}><Square /> {t('Stop')}</Button>
          </>
        ) : agent.status === 'PAUSED' ? (
          <>
            <Button size="sm" variant="primary" onClick={() => armFirst(t('{name} resumes once the account is armed.', { name: agent.name }), () => void act('resume'))}><Play /> {t('Resume')}</Button>
            <Button size="sm" onClick={() => act('stop')}><Square /> {t('Stop')}</Button>
          </>
        ) : (
          <Button size="sm" variant="primary" onClick={() => armFirst(t('{name} starts once the account is armed.', { name: agent.name }), () => void act('start'))}><Play /> {t('Start')}</Button>
        )}
        <Button size="sm" disabled={busy} onClick={() => cycle('analyze')} title={t('Ask the model and show the result without trading')}><ScanSearch /> {t('Analyze now')}</Button>
        <Button size="sm" disabled={busy} onClick={() => armFirst(t('{name} runs one cycle once the account is armed.', { name: agent.name }), () => void cycle('run'))} title={agent.executionMode === 'AUTO' ? t('One full cycle, placing an order if approved') : t('One full cycle, suggesting a trade if approved')}><StepForward /> {t('Run one cycle')}</Button>
        <span className="ml-auto flex gap-1">
          <Button size="icon" variant="ghost" aria-label={t('Edit {name}', { name: agent.name })} onClick={onEdit}><Pencil /></Button>
          <Button size="icon" variant="ghost" aria-label={t('Delete {name}', { name: agent.name })} disabled={agent.running} onClick={() => attempt(() => api.del(`/agents/${agent.id}`))}><Trash2 /></Button>
        </span>
      </div>
      <AgentMessage agentId={agent.id} agentName={agent.name} send={(run) => armFirst(t('{name} reads your message once the account is armed.', { name: agent.name }), run)} onSent={onSelect} />
    </Card>
  );
}

/** How many decisions an agent's list goes back. */
const LISTED = 60;

export function AgentsPage() {
  const source = useApp((s) => s.source);
  const allAgents = useApp((s) => s.agents);
  const accounts = useSourceAccounts();
  const ids = new Set(accounts.map((a) => a.id));
  const agents = allAgents.filter((a) => ids.has(a.accountId));
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [editing, setEditing] = useState<Agent | 'new' | null>(null);
  // A decision, or a scan among them.
  const [entryPicked, setEntryPicked] = useState<string | null>(null);
  const [managingTemplates, setManagingTemplates] = useState(false);

  const selected = agents.find((a) => a.id === selectedId) ?? agents[0];
  const { data, error, reload } = useQuery(
    async () => {
      if (!selected) return null;
      const { id } = selected;
      const [decisions, scans] = await Promise.all([
        api.get<DecisionRecord[]>(`/decisions?agentId=${id}&limit=${LISTED}`),
        // The decisions stay in view without them.
        api.get<PairScan[]>(`/agents/${id}/scans`).then((list) => ({ list, error: null }), (e: Error) => ({ list: [], error: e.message })),
      ]);
      return { id, entries: agentEntries(decisions, scans.list, LISTED), scansError: scans.error };
    },
    [selected?.id],
    ['decisions'],
  );
  // The last answer stays while another agent's loads, and must not show under that one's name.
  const shown = data && data.id === selected?.id ? data : undefined;
  const entries = shown?.entries;
  const unread = error ? t('Decisions could not be loaded: {error}', { error }) : shown?.scansError && t('Pair scans could not be loaded: {error}', { error: shown.scansError });
  const entry = entries?.find((e) => entryId(e) === entryPicked) ?? entries?.[0];

  return (
    <>
      <PageTitle
        title={t('AI Agents')}
        description={source === 'REPLAY'
          ? t('Agents on the replay tape. They run in the backend and stop when it stops.')
          : t('Agents on live {venues} data. They run in the backend and stop when it stops.', { venues: exchangeNames(accounts, true) })}
        action={
          <span className="flex gap-2">
            <Button onClick={() => setManagingTemplates(true)}><LayoutTemplate /> {t('Templates')}</Button>
            <Button variant="primary" onClick={() => setEditing('new')}><Plus /> {t('New agent')}</Button>
          </span>
        }
      />
      {agents.length === 0 ? (
        <EmptyState
          title={source === 'REPLAY' ? t('No agents on the replay yet') : t('No agents on live data yet')}
          detail={t('An agent asks your AI model for a decision on a schedule and trades through the risk limits you set.')}
          action={<Button variant="primary" onClick={() => setEditing('new')}><Plus /> {t('New agent')}</Button>}
        />
      ) : (
        <div className="grid gap-4 xl:grid-cols-[minmax(0,5fr)_minmax(0,4fr)_minmax(0,4fr)]">
          <div className="space-y-3">
            {agents.map((agent) => (
              <AgentCard key={agent.id} agent={agent} selected={agent.id === selected?.id} onSelect={() => { setSelectedId(agent.id); setEntryPicked(null); }} onEdit={() => setEditing(agent)} />
            ))}
          </div>
          <Card className="flex max-h-[720px] flex-col self-start">
            <CardHeader title={t('Decisions')} description={selected?.name} />
            <div className="min-h-0 flex-1 overflow-y-auto">
              {unread && <p className="px-5 pb-3 text-xs wrap-anywhere text-down" role="alert">{unread} <Button size="sm" onClick={reload}>{t('Retry')}</Button></p>}
              {selected && entries && (
                <AgentEntryList
                  entries={entries}
                  agentName={selected.name}
                  selected={entry && entryId(entry)}
                  onSelect={setEntryPicked}
                  emptyText={selected.autoPairs ? t('No decisions yet. The first cycle chooses the pairs.') : t('No decisions yet. Try Analyze now.')}
                />
              )}
            </div>
          </Card>
          <Card className="max-h-[720px] self-start overflow-y-auto">
            <CardHeader title={entry && 'scan' in entry ? t('Pair scan') : t('Decision detail')} />
            {!entry && <p className="px-5 pb-6 text-[13px] text-ink-3">{t('Select a decision to inspect it.')}</p>}
            {entry && ('scan' in entry
              ? selected && <ScanDetail key={entry.scan.id} scan={entry.scan} agent={selected} onScanned={(id) => { setEntryPicked(id); reload(); }} />
              : <DecisionDetail decision={entry.decision} />)}
          </Card>
        </div>
      )}
      {managingTemplates && <TemplatesDialog onClose={() => setManagingTemplates(false)} />}
      {editing && <AgentDialog agent={editing === 'new' ? null : editing} onClose={() => setEditing(null)} />}
    </>
  );
}
