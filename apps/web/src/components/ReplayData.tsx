import { Download, Trash2 } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import type { ReplayDataView, ReplayPair, ReplayPlan, SymbolId } from '@mochiprep/shared';
import { PairPicker } from '@/components/PairPicker';
import { Badge, Button, Dialog, Field, Input, Select } from '@/components/ui';
import { api } from '@/lib/api';
import { cancellable } from '@/lib/cancellable';
import { formatBytes, formatDuration } from '@/lib/estimates';
import { exchangeName } from '@/lib/venue';
import { attempt, useApp, useAssetKinds, usePairLists } from '@/store';
import { joinList, rich, t } from '@/lib/i18n';

const DAY = 86_400_000;

/** A UTC day as the `YYYY-MM-DD` a date input holds. */
const dayText = (ms: number) => new Date(ms).toISOString().slice(0, 10);
const dayMs = (text: string) => Date.parse(`${text}T00:00:00Z`);

/** What loading the picked dates takes, or why it cannot be worked out. */
function Estimate({ plan, error, noPairs }: Readonly<{ plan: ReplayPlan | null; error: string | null; noPairs: boolean }>) {
  if (noPairs) return <>{t('Choose at least one pair.')}</>;
  if (error) return <span className="text-down">{error}</span>;
  if (!plan) return <>{t('Working out what this needs...')}</>;
  if (plan.missingMinutes === 0) {
    return <>{t('Everything is saved already ({savedBytes}): it loads with no download.', { savedBytes: formatBytes(plan.savedBytes) })}</>;
  }
  const values = {
    days: Math.round((plan.missingMinutes / 1440 / plan.pairs) * 10) / 10,
    pairs: plan.pairs,
    exchanges: joinList(plan.exchanges.map(exchangeName)),
    duration: <strong>{formatDuration(plan.seconds)}</strong>,
    size: <strong>{formatBytes(plan.downloadBytes)}</strong>,
  };
  return (
    <>
      {plan.pairs === 1
        ? rich('Downloads {days} days for one pair from {exchanges}, in {duration} at the rate it allows, and takes about {size} on disk.', values)
        : rich('Downloads {days} days for each of {pairs} pairs from {exchanges}, in {duration} at the rates they allow, and takes about {size} on disk.', values)}
      {plan.savedBytes > 0 && ` ${t('{size} already saved for these dates is reused.', { size: formatBytes(plan.savedBytes) })}`}
    </>
  );
}

/** Saved bars cover `[start, end)`, not always whole days; people read the last day included. */
const spanText = (start: number, end: number) => t('{from} to {to}', { from: dayText(start), to: dayText(end - 1) });

const coins = (symbols: SymbolId[]) => symbols.map((symbol) => symbol.replace(/USDT$/, '')).join(', ');

/** The pairs by exchange, as "OKX: BTC, ETH · Bybit: BTC"; OKX's alone need no name. */
function pairNames(pairs: readonly ReplayPair[]): string {
  const exchanges = [...new Set(pairs.map((p) => p.exchange))];
  const of = (exchange: string) => pairs.filter((p) => p.exchange === exchange).map((p) => p.symbol);
  if (exchanges.length === 1 && exchanges[0] === 'okx') return coins(of('okx'));
  return exchanges.map((exchange) => `${exchangeName(exchange)}: ${coins(of(exchange))}`).join(' · ');
}

const pairKey = (p: ReplayPair) => `${p.exchange}:${p.symbol}`;

/**
 * Picks the replay's dates and pairs, says what loading them takes before anything downloads, and lists
 * the saved bars so the ones no longer needed can be deleted. Overlapping dates reuse saved bars.
 */
export function ReplayDataDialog({ onClose }: Readonly<{ onClose(): void }>) {
  const [view, setView] = useState<ReplayDataView | null>(null);
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const symbols = useApp((s) => s.symbols);
  const lists = usePairLists() ?? [];
  // Whose pair list the picker shows: each pair's bars come from its own exchange.
  const [exchange, setExchange] = useState('okx');
  // Null until the owner changes them: the backend's own choice until then.
  const [picked, setPicked] = useState<ReplayPair[] | null>(null);
  const pairs = picked ?? view?.pairs ?? [];
  const here = pairs.filter((p) => p.exchange === exchange).map((p) => p.symbol);
  const elsewhere = pairs.filter((p) => p.exchange !== exchange);
  const options = exchange === 'okx' ? symbols : (lists.find((l) => l.exchange === exchange)?.symbols ?? []);
  const locked = (view?.requiredPairs ?? []).filter((p) => p.exchange === exchange).map((p) => p.symbol);
  const kindOf = useAssetKinds(exchange);
  const pickHere = (next: SymbolId[]) => setPicked([...elsewhere, ...next.map((symbol) => ({ exchange, symbol }))]);
  const [plan, setPlan] = useState<ReplayPlan | null>(null);
  const [planError, setPlanError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<{ start: number; end: number } | null>(null);
  // Dates typed while the first answer was on its way are the owner's: defaults never replace them.
  const touched = useRef(false);
  const pick = (set: (text: string) => void) => (text: string) => {
    touched.current = true;
    set(text);
  };

  const reload = async () => {
    const next = await attempt(() => api.get<ReplayDataView>('/replay/data'));
    if (!next) return;
    setView(next);
    if (!touched.current && !from) {
      // The last dates picked, or the two weeks before OKX's history ends.
      const chosen = next.chosen ?? { from: next.latest - 14 * DAY, to: next.latest };
      setFrom(dayText(chosen.from));
      setTo(dayText(chosen.to - DAY));
    }
  };
  useEffect(() => void reload(), []);

  const range = from && to && pairs.length > 0 ? { from: dayMs(from), to: dayMs(to) + DAY, pairs } : null;
  useEffect(() => {
    // Cleared or changed dates or pairs: the old estimate no longer describes what Load would do.
    setPlan(null);
    setPlanError(null);
    if (!range || !view?.history) return;
    // An estimate for a choice no longer picked must not describe what Load would download.
    const request = cancellable();
    const timer = setTimeout(() => {
      api.post<ReplayPlan>('/replay/estimate', range).then(
        request.live(setPlan),
        request.live((e: Error) => setPlanError(e.message)),
      );
    }, 250);
    return () => {
      clearTimeout(timer);
      request.cancel();
    };
  }, [from, to, pairs.map(pairKey).join(), view?.history, view?.saved.length]);

  const load = async () => {
    if (!range) return;
    const ok = await attempt(() => api.post('/replay/load', range));
    if (ok) {
      await useApp.getState().refreshState();
      onClose();
    }
  };
  const remove = async () => {
    if (!deleting) return;
    const next = await attempt(() => api.post<ReplayDataView>('/replay/data/delete', { from: deleting.start, to: deleting.end }));
    setDeleting(null);
    if (next) setView(next);
  };

  return (
    <Dialog open onOpenChange={onClose} title={t('Replay data')} description={t("Recorded one-minute bars, each pair's from its own exchange. Pick the dates and the pairs to replay; only the minutes not saved yet are downloaded.")} wide>
      {view && !view.history ? (
        <p className="text-[13px] text-ink-2">{t('Offline, the replay plays the bundled synthetic tape, so there is no recorded history to download.')}</p>
      ) : (
        <div className="space-y-4" data-testid="replay-data">
          <div className="grid gap-3 sm:grid-cols-2">
            <Field label={t('From (UTC)')}>
              <Input type="date" aria-label={t('Replay from')} value={from} max={view ? dayText(view.latest - DAY) : undefined} onChange={(e) => pick(setFrom)(e.target.value)} />
            </Field>
            <Field label={t('To, included (UTC)')}>
              <Input type="date" aria-label={t('Replay to')} value={to} max={view ? dayText(view.latest - DAY) : undefined} onChange={(e) => pick(setTo)(e.target.value)} />
            </Field>
          </div>
          {view && (
            <div className="space-y-2">
              {lists.length > 1 && (
                <Field label={t('Exchange')} hint={t('The pairs below are this exchange\'s, and so are their bars and prices.')}>
                  <Select aria-label={t('Replay exchange')} value={exchange} onChange={(e) => setExchange(e.target.value)}>
                    {lists.map((l) => <option key={l.exchange} value={l.exchange}>{l.name}</option>)}
                  </Select>
                </Field>
              )}
              <div data-testid="replay-pairs">
                <span className="mb-1 block text-xs font-semibold text-ink-2">{t('Pairs ({count} of up to {max})', { count: pairs.length, max: view.maxPairs })}</span>
                <PairPicker options={options} value={here} onChange={pickHere} max={view.maxPairs - elsewhere.length} locked={locked} kindOf={kindOf} />
                {elsewhere.length > 0 && (
                  <span className="mt-1 block text-[11px] text-ink-2" data-testid="replay-pairs-elsewhere">{t('Also replays {pairs}.', { pairs: pairNames(elsewhere) })}</span>
                )}
                <span className="mt-1 block text-[11px] text-ink-3">{t('Add more pairs in Settings.')}</span>
              </div>
            </div>
          )}
          <div className="rounded-md bg-surface-2 px-3 py-2.5 text-[13px] text-ink-2" data-testid="replay-estimate">
            <Estimate plan={plan} error={planError} noPairs={picked?.length === 0} />
            {view && (
              <span className="mt-1 block text-[11px] text-ink-3">
                {t('Includes {warmupDays} days before the start, so indicators are ready on the first bar. At most {maxDays} days; the last day is the day before today (UTC).', { warmupDays: view.warmupDays, maxDays: view.maxDays })}
              </span>
            )}
          </div>
          <div className="flex justify-end gap-2">
            <Button onClick={onClose}>{t('Cancel')}</Button>
            <Button variant="primary" disabled={!plan || !range} onClick={load}>
              <Download /> {plan && plan.missingMinutes > 0 ? t('Download and load') : t('Load')}
            </Button>
          </div>

          <section>
            <h3 className="mb-1.5 text-xs font-semibold text-ink-2">{t('Saved on this computer')}</h3>
            {view?.saved.length === 0 ? (
              <p className="text-[13px] text-ink-3">{t('Nothing yet.')}</p>
            ) : (
              <ul className="divide-y divide-line rounded-md border border-line">
                {view?.saved.map((s) => (
                  <li key={s.start} className="flex flex-wrap items-center gap-2 px-3 py-2 text-[13px]" data-testid="saved-range">
                    <span className="num font-semibold">{spanText(s.start, s.end)}</span>
                    <span className="num text-ink-3">{formatBytes(s.bytes)}</span>
                    {!s.complete && <Badge tone="warn">{t('Partly saved')}</Badge>}
                    {s.inUse && <Badge tone="info">{t('In use')}</Badge>}
                    <Button size="sm" variant="ghost" className="ml-auto" disabled={s.inUse} title={s.inUse ? t('The loaded replay uses these bars. Load other dates first.') : undefined} onClick={() => setDeleting({ start: s.start, end: s.end })}>
                      <Trash2 /> {t('Delete')}
                    </Button>
                    <span className="w-full text-[11px] text-ink-3">{pairNames(s.pairs)}</span>
                  </li>
                ))}
              </ul>
            )}
          </section>
        </div>
      )}
      {deleting && (
        <Dialog open onOpenChange={() => setDeleting(null)} title={t('Delete these bars?')} description={t('{dates}, every pair on every exchange. Loading these dates again downloads them again.', { dates: spanText(deleting.start, deleting.end) })}>
          <div className="flex justify-end gap-2">
            <Button onClick={() => setDeleting(null)}>{t('Cancel')}</Button>
            <Button variant="danger" onClick={remove} data-testid="confirm-delete-replay">{t('Delete')}</Button>
          </div>
        </Dialog>
      )}
    </Dialog>
  );
}
