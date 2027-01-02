import { ArrowRight, FileDown, Info } from 'lucide-react';
import { useMemo, useState } from 'react';
import type { ArenaRow } from '@mochiprep/shared';
import { EquityChart } from '@/components/charts';
import { ExportDialog } from '@/components/ExportDialog';
import { PageTitle } from '@/components/Shell';
import { VenueBadge } from '@/components/trading';
import { exchangeName } from '@/lib/venue';
import { Badge, Button, Card, CardHeader, EmptyState, Segmented, Table } from '@/components/ui';
import { arenaCsv } from '@/lib/arenaCsv';
import { pairsLabel } from '@/lib/auto-pairs';
import { ARENA_VIEWS, arenaView, compareArenaRows, isExchangeView, isOpenOnlyView, type ArenaView } from '@/lib/arena';
import { money, pct, pnlClass, signedMoney } from '@/lib/format';
import { oneOf, useRemembered } from '@/lib/remembered';
import { profitTerm } from '@/lib/terms';
import { cn } from '@/lib/utils';
import { useApp, useRecordedReplay } from '@/store';
import { currentLocale, msg, t, tn } from '@/lib/i18n';

const SERIES = ['--series-1', '--series-2', '--series-3', '--series-4', '--series-5', '--series-6'];
const CHARTED = SERIES.length;

/**
 * Bybit's closed-PnL records name one closing order each, with no position id or open time, so a
 * closed Bybit position's lifetime cannot be rebuilt and its result drops out (docs/EXCHANGES.md).
 */
export const BYBIT_OPEN_ONLY_NOTE = msg("Results cover open positions only: closed Bybit positions are not counted, since Bybit's closed-PnL records cannot rebuild a position's lifetime. The leaderboard is not cumulative performance.");

/** Binance keeps no closed-position record, so a closed Binance position's result drops out as Bybit's does. */
export const BINANCE_OPEN_ONLY_NOTE = msg("Results cover open positions only: closed Binance positions are not counted, since Binance keeps no record that rebuilds a closed position. The leaderboard is not cumulative performance.");

const OPEN_ONLY_NOTES: Partial<Record<ArenaView, string>> = { BYBIT: BYBIT_OPEN_ONLY_NOTE, BINANCE: BINANCE_OPEN_ONLY_NOTE };

/** The exchange a view is named for, in its empty state and leaderboard. */
const VIEW_EXCHANGE: Partial<Record<ArenaView, string>> = { OKX: 'OKX', BYBIT: 'Bybit', BINANCE: 'Binance' };

const NOTES: Record<'REPLAY' | 'LIVE', string> = {
  REPLAY: msg('Replay results on recorded OKX bars. Every agent saw the same bars, so runs are comparable, but past results say nothing about what comes next.'),
  LIVE: msg('Live prices of each paper account\'s own exchange, simulated locally. Agents on different exchanges or started at different times are not directly comparable.'),
};

/** What the view's numbers are. An exchange view adds its open-positions-only caveat, where it has one. */
export function viewNote(view: ArenaView): string {
  if (view === 'REPLAY' || view === 'LIVE') return t(NOTES[view]);
  const note = t("Agents trading on {exchange} accounts, demo or real money. {pnl} is the agent's own: deposits and transfers do not count, but manual trades that change its net position do. Agents sharing a pair on one account have no separate {pnl}.", { exchange: VIEW_EXCHANGE[view] ?? 'OKX' });
  const openOnly = OPEN_ONLY_NOTES[view];
  return openOnly ? `${note} ${t(openOnly)}` : note;
}

export function chartNote(charted: number, view: ArenaView): string {
  // An open-positions-only caveat (Bybit's, Binance's) stays on its chart even when the chart shows only the first agents.
  const openOnly = OPEN_ONLY_NOTES[view];
  if (openOnly) {
    const lead = charted > CHARTED ? t('First {shown} of {total} agents, USDT.', { shown: CHARTED, total: charted }) : t("Each agent's own {pnl} on its open positions, USDT.");
    return `${lead} ${t(openOnly)}`;
  }
  if (charted > CHARTED) return t('First {shown} of {total} agents, USDT.', { shown: CHARTED, total: charted });
  if (isExchangeView(view)) return t("Each agent's own {pnl} since it was made, USDT. A position adds its result when it closes.");
  return t('Paper accounts, USDT, sampled on the backend.');
}

export function ArenaPage() {
  const arena = useApp((s) => s.arena);
  const agents = useApp((s) => s.agents);
  const globalSource = useApp((s) => s.source);
  const setPage = useApp((s) => s.setPage);
  const [view, setView] = useRemembered<ArenaView>('arena.view', globalSource, oneOf(ARENA_VIEWS));
  const rows = arena.filter((r) => arenaView(r) === view);
  const okx = isExchangeView(view);
  const recorded = useRecordedReplay();
  // The CSV and its row count, taken together when Export is pressed.
  const [csv, setCsv] = useState<{ text: string; count: number } | null>(null);

  // Paper rows chart their account's equity; exchange rows their own P&L, since deposits move equity.
  const charted = rows.filter((r) => (okx ? r.pnlCurve.length > 0 : r.attribution === 'ACCOUNT'));
  /** Color follows creation order among charted agents, so sorting never repaints one. */
  const colors = useMemo(() => new Map(charted.map((r, i) => [r.agentId, SERIES[i]])), [charted.map((r) => r.agentId).join()]);
  const ranked = [...rows].sort(compareArenaRows);
  const series = useMemo(
    () =>
      charted.slice(0, CHARTED).map((r) => ({
        id: r.agentId,
        name: r.agentName,
        color: colors.get(r.agentId)!,
        points: okx ? r.pnlCurve.map((p) => ({ ts: p.ts, equity: p.pnl })) : r.curve,
      })),
    [arena, view],
  );
  // A row does not say whether its agent chooses its own pairs; the agent does.
  const pairs = (r: ArenaRow) => pairsLabel({ autoPairs: agents.find((a) => a.id === r.agentId)?.autoPairs, symbols: r.symbols });
  const capitals = new Set(charted.map((r) => Number(r.initialBalance)));

  return (
    <>
      <PageTitle
        title={t('Trading Arena')}
        description={t('Agents ranked side by side: on the replay, on live prices with paper money, on OKX, on Bybit, or on Binance.')}
        action={
          <Segmented
            label={t('Arena market')}
            value={view}
            onChange={setView}
            options={[
              { value: 'REPLAY', label: t('Historical replay') },
              { value: 'LIVE', label: t('Live paper') },
              { value: 'OKX', label: 'OKX' },
              { value: 'BYBIT', label: 'Bybit' },
              { value: 'BINANCE', label: 'Binance' },
            ]}
          />
        }
      />
      <p className="mb-3 flex items-start gap-1.5 text-xs text-ink-2">
        <Info className="mt-px size-3.5 shrink-0" />
        <span>
          {view === 'REPLAY' && !recorded
            ? t('Synthetic replay results. Every agent saw the same tape, so runs are comparable, but they say nothing about real markets.')
            : viewNote(view)}{' '}
          {t('Short-term returns do not predict future performance.')}
          {!okx && capitals.size > 1 && ` ${t('Starting capital differs between these agents, so compare returns, not USDT.')}`}
        </span>
      </p>
      {rows.length === 0 ? (
        <EmptyState
          title={okx ? t('No agents on {exchange} accounts yet', { exchange: VIEW_EXCHANGE[view] ?? 'OKX' }) : t('No agents on this market yet')}
          action={<Button onClick={() => setPage('ai', 'agents')}>{t('Create an agent')} <ArrowRight /></Button>}
        />
      ) : (
        <div className="space-y-3">
          <Card>
            <CardHeader
              title={okx ? t('{pnl} curves') : t('Equity curves')}
              description={chartNote(charted.length, view)}
            />
            {charted.length === 0 ? (
              <p className="px-6 pb-6 text-[13px] text-ink-3">
                {okx ? t('No agent here has a {pnl} of its own yet: it has no attributed position, or it shares its pair.') : t('Nothing to chart yet.')}
              </p>
            ) : (
              <div className="h-80 pb-3"><EquityChart series={series} baseline={okx ? 0 : undefined} /></div>
            )}
          </Card>
          <Card>
            <CardHeader title={t('Leaderboard')} description={isOpenOnlyView(view) ? t('Sorted by {pnl} on open positions. Closed {exchange} positions are not counted.', { exchange: VIEW_EXCHANGE[view] ?? '' }) : okx ? t('Sorted by {pnl}.') : t('Sorted by return.')} action={<Button size="sm" onClick={() => setCsv({ text: arenaCsv(ranked), count: ranked.length })}><FileDown /> {t('Export CSV')}</Button>} />
            <Table head={['#', t('Agent'), t('Provider / Model'), { figure: t('Equity') }, { figure: t('Return') }, { figure: profitTerm(currentLocale()) }, { figure: t('Realized') }, { figure: t('Max DD') }, { figure: t('Win rate') }, { figure: t('Trades') }, { figure: t('AI cost') }]}>
              {ranked.map((r: ArenaRow, i) => (
                <tr key={r.agentId} data-testid="arena-row">
                  <td className="num text-ink-3">{i + 1}</td>
                  <td>
                    <span className="inline-flex items-center gap-2 font-semibold">
                      <span className="size-2 rounded-full" style={{ background: colors.get(r.agentId) ? `var(${colors.get(r.agentId)})` : 'var(--ink-3)' }} />
                      {r.agentName}
                      {r.isMock && <Badge tone="info">{t('Mock')}</Badge>}
                      {r.venue !== 'PAPER' && <VenueBadge venue={r.venue} />}
                      {r.venue === 'PAPER' && r.source === 'LIVE' && <Badge tone="neutral">{exchangeName(r.marketExchange)}</Badge>}
                      {r.attribution === 'SHARED' && (
                        <span title={t('Another agent on this account trades one of the same pairs, so its {pnl} cannot be split.')}>
                          <Badge tone="warn">{t('Shared pair')}</Badge>
                        </span>
                      )}
                      {r.historyUnavailable && <Badge tone="warn">{r.historyUnavailable}</Badge>}
                    </span>
                    <span className="block truncate text-xs text-ink-3" title={pairs(r).title}>{pairs(r).text}</span>
                  </td>
                  <td className="text-ink-2">{r.providerName}<span className="block text-xs text-ink-3">{r.model}</span></td>
                  <td className="num text-right">
                    {money(r.equity)}
                    {r.attribution !== 'ACCOUNT' && <span className="block text-xs text-ink-3">{t('whole account')}</span>}
                  </td>
                  <td className={cn('num text-right font-semibold', pnlClass(r.returnPct))}>{pct(r.returnPct)}</td>
                  <td className={cn('num text-right font-semibold', pnlClass(r.pnl))}>{signedMoney(r.pnl)}</td>
                  <td className={cn('num text-right', pnlClass(r.realizedPnl))}>{signedMoney(r.realizedPnl)}</td>
                  <td className="num text-right">{r.maxDrawdownPct === null ? '–' : `${r.maxDrawdownPct.toFixed(2)}%`}</td>
                  <td className="num text-right">{r.winRatePct === null ? '–' : `${r.winRatePct.toFixed(0)}%`}</td>
                  <td className="num text-right">{r.tradeCount}</td>
                  <td className="num text-right">{r.isMock ? t('Free') : r.estimatedAiCost === null ? t('Unknown') : `$${Number(r.estimatedAiCost).toFixed(4)}`}</td>
                </tr>
              ))}
            </Table>
          </Card>
        </div>
      )}
      {csv !== null && (
        <ExportDialog
          title={t('Export leaderboard')}
          description={tn('{n} agent on this market, in leaderboard order. It holds no keys or account details.', '{n} agents on this market, in leaderboard order. It holds no keys or account details.', csv.count)}
          label={t('Leaderboard CSV')}
          text={csv.text}
          filename={`mochiprep-arena-${view.toLowerCase()}.csv`}
          mime="text/csv"
          copied={t('Copied the leaderboard')}
          onClose={() => setCsv(null)}
        />
      )}
    </>
  );
}
