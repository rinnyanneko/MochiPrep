import { Download, Trash2 } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import type { ReplayDataView, ReplayPlan, SymbolId } from '@mochiprep/shared';
import { PairPicker } from '@/components/PairPicker';
import { Badge, Button, Dialog, Field, Input } from '@/components/ui';
import { api } from '@/lib/api';
import { cancellable } from '@/lib/cancellable';
import { formatBytes, formatDuration } from '@/lib/estimates';
import { attempt, useApp } from '@/store';
import { rich, t } from '@/lib/i18n';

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
    duration: <strong>{formatDuration(plan.seconds)}</strong>,
    size: <strong>{formatBytes(plan.downloadBytes)}</strong>,
  };
  return (
    <>
      {plan.pairs === 1
        ? rich("Downloads {days} days for one pair, in {duration} at OKX's rate limit, and takes about {size} on disk.", values)
        : rich("Downloads {days} days for each of {pairs} pairs, in {duration} at OKX's rate limit, and takes about {size} on disk.", values)}
      {plan.savedBytes > 0 && ` ${t('{size} already saved for these dates is reused.', { size: formatBytes(plan.savedBytes) })}`}
    </>
  );
}

/** Saved bars cover `[start, end)`, not always whole days; people read the last day included. */
const spanText = (start: number, end: number) => t('{from} to {to}', { from: dayText(start), to: dayText(end - 1) });

const pairNames = (pairs: SymbolId[]) => pairs.map((symbol) => symbol.replace(/USDT$/, '')).join(', ');

/**
 * Picks the replay's dates and pairs, says what loading them takes before anything downloads, and lists
 * the saved bars so the ones no longer needed can be deleted. Overlapping dates reuse saved bars.
 */
export function ReplayDataDialog({ onClose }: Readonly<{ onClose(): void }>) {
  const [view, setView] = useState<ReplayDataView | null>(null);
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const symbols = useApp((s) => s.symbols);
  // Null until the owner changes them: the backend's own choice until then.
  const [picked, setPicked] = useState<SymbolId[] | null>(null);
  const pairs = picked ?? view?.pairs ?? [];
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
  }, [from, to, pairs.join(), view?.history, view?.saved.length]);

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
    <Dialog open onOpenChange={onClose} title={t('Replay data')} description={t('Recorded OKX one-minute bars. Pick the dates and the pairs to replay; only the minutes not saved yet are downloaded.')} wide>
      {view && !view.history ? (
        <p className="text-[13px] text-ink-2">{t('Offline, the replay plays the bundled synthetic tape, so there is no OKX history to download.')}</p>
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
            <div data-testid="replay-pairs">
              <span className="mb-1 block text-xs font-semibold text-ink-2">{t('Pairs ({count} of up to {max})', { count: pairs.length, max: view.maxPairs })}</span>
              <PairPicker options={symbols} value={pairs} onChange={setPicked} max={view.maxPairs} locked={view.requiredPairs} />
              <span className="mt-1 block text-[11px] text-ink-3">{t('Add more pairs in Settings.')}</span>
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
        <Dialog open onOpenChange={() => setDeleting(null)} title={t('Delete these bars?')} description={t('{dates}, every pair. Loading these dates again downloads them again.', { dates: spanText(deleting.start, deleting.end) })}>
          <div className="flex justify-end gap-2">
            <Button onClick={() => setDeleting(null)}>{t('Cancel')}</Button>
            <Button variant="danger" onClick={remove} data-testid="confirm-delete-replay">{t('Delete')}</Button>
          </div>
        </Dialog>
      )}
    </Dialog>
  );
}
