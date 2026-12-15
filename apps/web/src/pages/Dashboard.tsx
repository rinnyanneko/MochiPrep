import { writeRemembered } from '@/lib/remembered';
import { ArrowRight } from 'lucide-react';
import { useMemo } from 'react';
import type { EquityPoint, Fill, PositionView } from '@mochiprep/shared';
import { EquityChart } from '@/components/charts';
import { Mochi } from '@/components/Mochi';
import { PageTitle } from '@/components/Shell';
import { SignalsCard } from '@/components/SignalsCard';
import { AccountPicker, DecisionList, FillsTable, PositionsTable } from '@/components/trading';
import { Button, Card, CardHeader, EmptyState, Stat, StatStrip } from '@/components/ui';
import { api } from '@/lib/api';
import { exchangeNames } from '@/lib/venue';
import { money, pct, pnlClass, signedMoney } from '@/lib/format';
import { returnPct } from '@/lib/returns';
import { useApp, useQuery, useSourceAccounts } from '@/store';
import { t, tc, tn } from '@/lib/i18n';

function Welcome() {
  const setPage = useApp((s) => s.setPage);
  const steps = [
    { title: t('Add an AI provider key'), detail: t('Settings → AI providers. Keys stay on this computer.'), page: 'settings', tab: 'ai', action: t('Open settings'), testid: 'add-ai-key' },
    { title: t('Create an agent'), detail: t('Pick a model, pairs, risk limits and the account it trades: paper, or a connected OKX account.'), page: 'ai', tab: 'agents', action: t('Create an agent') },
    { title: t('Watch it trade'), detail: t('Positions, {pnl} and every decision show up here.'), page: 'trading', tab: undefined, action: t('Open trading') },
  ] as const;
  return (
    <Card className="mx-auto mt-6 max-w-2xl">
      <div className="flex items-center gap-3 border-b border-line px-5 py-4">
        <Mochi mood="sleeping" size={36} />
        <div>
          <h1 className="text-base font-semibold">{t('Get started')}</h1>
          <p className="text-xs text-ink-3">{t('AI agents for USDT perpetuals, on paper or on your OKX account.')}</p>
        </div>
      </div>
      <ol className="divide-y divide-line">
        {steps.map((step, i) => (
          <li key={step.title} className="flex items-center gap-4 px-5 py-3.5">
            <span className="num grid size-6 shrink-0 place-content-center rounded-full border border-line text-xs text-ink-2">{i + 1}</span>
            <div className="min-w-0 flex-1">
              <div className="text-[13px] font-medium">{step.title}</div>
              <div className="text-xs text-ink-3">{step.detail}</div>
            </div>
            <Button size="sm" variant={i === 0 ? 'primary' : 'secondary'} onClick={() => setPage(step.page, step.tab)} data-testid={'testid' in step ? step.testid : undefined}>
              {step.action} <ArrowRight />
            </Button>
          </li>
        ))}
      </ol>
    </Card>
  );
}

/** Sums accounts at each timestamp, carrying every account's last value forward. */
function combine(curves: EquityPoint[][]): { ts: number; equity: number }[] {
  const times = [...new Set(curves.flat().map((p) => p.ts))].sort((a, b) => a - b);
  const cursors = curves.map(() => 0);
  // An account that does not exist yet counts at its opening equity, not as a jump from zero.
  const current = curves.map((curve) => Number(curve[0]?.equity ?? 0));
  return times.map((ts) => {
    curves.forEach((curve, i) => {
      while (cursors[i]! < curve.length && curve[cursors[i]!]!.ts <= ts) {
        current[i] = Number(curve[cursors[i]!]!.equity);
        cursors[i]!++;
      }
    });
    return { ts, equity: current.reduce((a, b) => a + b, 0) };
  });
}

export function DashboardPage() {
  const accounts = useSourceAccounts();
  const allAccounts = useApp((s) => s.accounts);
  const accountsLoaded = useApp((s) => s.versions.accounts > 0);
  const source = useApp((s) => s.source);
  const accountId = useApp((s) => s.accountId);
  const agents = useApp((s) => s.agents);
  const decisions = useApp((s) => s.decisions);
  const setPage = useApp((s) => s.setPage);
  const locale = useApp((s) => s.locale);

  // The picked account can vanish under us (deleted elsewhere), so an unknown id means all accounts.
  const picked = accounts.find((a) => a.id === accountId);
  const scope = picked ? [picked] : accounts;
  const ids = scope.map((a) => a.id).join(',');
  const names = useMemo(() => new Map(accounts.map((a) => [a.id, a.name])), [accounts]);

  const { data: curves } = useQuery(() => Promise.all(scope.map((a) => api.get<EquityPoint[]>(`/accounts/${a.id}/equity?limit=800`))), [ids], ['arena']);
  const { data: positions } = useQuery(() => Promise.all(scope.map((a) => api.get<PositionView[]>(`/accounts/${a.id}/positions`))).then((r) => r.flat()), [ids], ['positions']);
  const { data: fills } = useQuery(
    () => Promise.all(scope.map((a) => api.get<Fill[]>(`/accounts/${a.id}/fills?limit=8`))).then((r) => r.flat().sort((a, b) => b.ts - a.ts).slice(0, 8)),
    [ids],
    ['orders'],
  );

  const series = useMemo(() => [{ id: 'equity', name: t('Equity'), color: '--series-1', points: combine(curves ?? []) }], [curves, locale]);

  // Until the first load, "no accounts" only means "not fetched yet".
  if (!accountsLoaded) return null;
  if (allAccounts.length === 0) return <Welcome />;

  const sum = (pick: (a: (typeof scope)[number]) => string) => scope.reduce((total, a) => total + Number(pick(a)), 0);
  const change = returnPct(scope);
  // Without starting capital there is no dashed line to draw.
  const initial = Number.isNaN(change) ? undefined : sum((a) => a.initialBalance);
  const equity = sum((a) => a.balance.equity);
  const realized = sum((a) => a.balance.realizedPnl);
  const unrealized = sum((a) => a.balance.unrealizedPnl);
  const scopeIds = new Set(scope.map((a) => a.id));
  const active = agents.filter((a) => a.running && scopeIds.has(a.accountId));

  return (
    <>
      <PageTitle
        title={t('Dashboard')}
        description={`${source === 'REPLAY' ? tn('{n} replay account.', '{n} replay accounts.', scope.length) : tn('{n} live-data account.', '{n} live-data accounts.', scope.length)} ${t('Paper numbers come from the local ledger, exchange numbers from {venues}.', { venues: exchangeNames(scope.map((a) => a.venue)) })}`}
        action={<AccountPicker allowAll />}
      />
      {scope.length === 0 ? (
        <EmptyState
          title={source === 'LIVE' ? t('No live-data accounts yet') : t('No replay accounts yet')}
          action={<Button onClick={() => setPage('trading')}>{t('Create one in Trading')} <ArrowRight /></Button>}
        />
      ) : (
        <div className="space-y-4">
          <SignalsCard />
          <StatStrip>
            <Stat label={t('Total equity')} value={<span data-testid="total-equity">{money(equity)}</span>} sub={<span className={pnlClass(change)}>{pct(change)}</span>} />
            <Stat label={t('Wallet balance')} value={money(sum((a) => a.balance.walletBalance))} sub="USDT" />
            <Stat label={tc('balance', 'Available')} value={money(sum((a) => a.balance.availableBalance))} sub={t('{amount} in margin', { amount: money(sum((a) => a.balance.usedMargin)) })} />
            <Stat label={t('Realized {pnl}')} value={<span className={pnlClass(realized)}>{signedMoney(realized)}</span>} sub={t('Fees {amount}', { amount: money(sum((a) => a.balance.feesPaid)) })} />
            <Stat label={t('Unrealized {pnl}')} value={<span className={pnlClass(unrealized)}>{signedMoney(unrealized)}</span>} sub={t('{count} open', { count: positions?.length ?? 0 })} />
            <Stat label={t('Active agents')} value={active.length} sub={t('of {total}', { total: agents.filter((a) => scopeIds.has(a.accountId)).length })} />
          </StatStrip>

          <div className="grid gap-4 xl:grid-cols-3">
            <Card className="xl:col-span-2">
              <CardHeader title={t('Performance')} description={initial === undefined ? t('Equity in USDT.') : t('Equity in USDT. The dashed line is starting capital.')} />
              <div className="h-72 pb-3">
                <EquityChart series={series} baseline={initial} />
              </div>
            </Card>
            <Card className="flex max-h-[376px] flex-col">
              <CardHeader title={t('Latest AI decisions')} action={<Button size="sm" variant="ghost" onClick={() => { writeRemembered('history.outcome', ''); setPage('ai', 'decisions'); }}>{t('All')}</Button>} />
              <div className="min-h-0 flex-1 overflow-y-auto">
                <DecisionList
                  decisions={decisions.filter((d) => scopeIds.has(d.accountId)).slice(0, 12)}
                  onSelect={(decision) => {
                    writeRemembered('history.outcome', '');
                    setPage('ai', 'decisions', decision.id);
                  }}
                  emptyText={t('No decisions yet. Start an agent, then press play.')}
                />
              </div>
            </Card>
          </div>

          <Card>
            <CardHeader title={t('Open positions')} />
            <PositionsTable positions={positions ?? []} actions={false} accountNames={names} />
          </Card>
          <Card>
            <CardHeader title={t('Recent trades')} />
            <FillsTable fills={fills ?? []} />
          </Card>
        </div>
      )}
    </>
  );
}
