import { ScanSearch } from 'lucide-react';
import { useState } from 'react';
import type { Agent, DecisionRecord, PairChange, PairScan } from '@mochiprep/shared';
import { AiUse, DecisionRow, RawResponse, Row, TRIGGERS, When } from '@/components/trading';
import { Badge, Button, type Tone } from '@/components/ui';
import { api } from '@/lib/api';
import { AUTO, entryId, type AgentEntry } from '@/lib/auto-pairs';
import { msg, t } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { attempt, useDateTime } from '@/store';

const OUTCOME: Record<PairScan['outcome'], { label: string; tone: Tone }> = {
  PICKED: { label: msg('Pairs chosen'), tone: 'accent' },
  NO_PAIRS: { label: msg('No suitable pairs'), tone: 'neutral' },
  NO_SLOTS: { label: msg('No free slot'), tone: 'neutral' },
  FAILED: { label: msg('Scan failed'), tone: 'down' },
  STOPPED: { label: msg('Scan stopped'), tone: 'neutral' },
};

/** The mark of each change, and how it is read out. */
const CHANGE: Record<PairChange['change'], { mark: string; label: string; className: string }> = {
  ADDED: { mark: '+', label: msg('Added'), className: 'text-up' },
  KEPT: { mark: '=', label: msg('Kept'), className: 'text-ink-2' },
  LEAVING: { mark: '→', label: msg('Leaving'), className: 'text-warn' },
  DROPPED: { mark: '-', label: msg('Dropped'), className: 'text-ink-3' },
  SKIPPED: { mark: '×', label: msg('Not used'), className: 'text-ink-3' },
};

const picked = (scan: PairScan) => scan.changes.filter((c) => c.change === 'ADDED' || c.change === 'KEPT');

/** How the exchange's pairs became the agent's. Null for a scan that did not get to choose. */
function counts(scan: PairScan): string | null {
  if (scan.outcome !== 'PICKED' && scan.outcome !== 'NO_PAIRS') return null;
  return t('{market} pairs → {looked} looked at → {picked} picked', { market: scan.market, looked: scan.looked, picked: picked(scan).length });
}

const OutcomeBadge = ({ scan }: { scan: PairScan }) => <Badge tone={OUTCOME[scan.outcome].tone}>{t(OUTCOME[scan.outcome].label)}</Badge>;

export function ScanRow({ scan, agentName, selected, onSelect }: Readonly<{ scan: PairScan; agentName: string; selected: boolean; onSelect(): void }>) {
  return (
    <button
      type="button"
      data-testid="scan-row"
      onClick={onSelect}
      className={cn('flex w-full flex-col gap-1 px-5 py-2.5 text-left transition-colors hover:bg-surface-2', selected && 'bg-surface-2')}
    >
      <span className="flex flex-wrap items-center gap-2">
        <span className="text-[13px] font-semibold">{agentName}</span>
        <span className="num text-xs text-ink-2">{AUTO}</span>
        <OutcomeBadge scan={scan} />
        <span className="num ml-auto text-[11px] text-ink-3"><When ts={scan.ts} /></span>
      </span>
      <span className="line-clamp-1 text-xs wrap-anywhere text-ink-3">{scan.detail ?? (picked(scan).map((c) => c.symbol).join(', ') || counts(scan))}</span>
    </button>
  );
}

/** An agent's decisions with the scans that chose its pairs among them. */
export function AgentEntryList({ entries, agentName, selected, onSelect, emptyText }: Readonly<{ entries: AgentEntry[]; agentName: string; selected?: string; onSelect(id: string): void; emptyText: string }>) {
  if (entries.length === 0) return <p className="px-5 py-8 text-center text-[13px] text-ink-3">{emptyText}</p>;
  return (
    <ul className="divide-y divide-line">
      {entries.map((entry) => {
        const id = entryId(entry);
        return (
          <li key={id}>
            {'scan' in entry
              ? <ScanRow scan={entry.scan} agentName={agentName} selected={id === selected} onSelect={() => onSelect(id)} />
              : <DecisionRow decision={entry.decision} selected={id === selected} onSelect={(d: DecisionRecord) => onSelect(d.id)} />}
          </li>
        );
      })}
    </ul>
  );
}

/** What one scan looked at and changed. `onScanned` gets the id of the scan that Scan now ran. */
export function ScanDetail({ scan, agent, onScanned }: Readonly<{ scan: PairScan; agent: Agent; onScanned(id: string): void }>) {
  const dateTime = useDateTime();
  const [busy, setBusy] = useState(false);
  const scanNow = async () => {
    setBusy(true);
    const record = await attempt(() => api.post<PairScan>(`/agents/${agent.id}/scan`));
    setBusy(false);
    if (record) onScanned(record.id);
  };
  const line = counts(scan);
  const asked = scan.latencyMs !== null;
  // The first failures leave the time as it was, so the next cycle tries again.
  const due = scan.nextScanAt === null || scan.nextScanAt <= scan.ts;
  return (
    <div className="space-y-4 p-5 pt-3" data-testid="scan-detail">
      <div className="flex flex-wrap items-center gap-2">
        <OutcomeBadge scan={scan} />
        {agent.autoPairs && <Button size="sm" className="ml-auto" disabled={busy} onClick={scanNow}><ScanSearch /> {t('Scan now')}</Button>}
      </div>

      <section>
        <Row label={t('Time')}>{dateTime(scan.ts)}</Row>
        <Row label={t('Next scan')}>{due ? t('With the next cycle') : dateTime(scan.nextScanAt)}</Row>
        <Row label={t('Run by')}>{scan.trigger === 'SCAN_NOW' ? t('Scan now') : t(TRIGGERS[scan.trigger])}</Row>
        <Row label={t('Agent')}>{agent.name}</Row>
        <Row label={t('Model')}>{scan.model}</Row>
      </section>

      {scan.detail && <p className="rounded-md bg-down-soft px-3 py-2 text-[13px] wrap-anywhere text-down">{scan.detail}</p>}

      {(line || scan.changes.length > 0) && (
        <section data-testid="scan-changes">
          {line && <h3 className="mb-1 text-xs font-semibold text-ink-2">{line}</h3>}
          <ul className="space-y-1">
            {scan.changes.map((c, n) => (
              <li key={n} className="flex items-start gap-2 text-[13px]">
                <span aria-hidden className={cn('num w-3 shrink-0 text-center font-semibold', CHANGE[c.change].className)}>{CHANGE[c.change].mark}</span>
                <span className="min-w-0">
                  <span className="sr-only">{t(CHANGE[c.change].label)} </span>
                  <span className="num font-medium wrap-anywhere">{c.symbol}</span>
                  <span className="block text-xs wrap-anywhere text-ink-3">
                    {c.reason}
                    {c.change === 'LEAVING' && `. ${t('Leaves once nothing is open on it.')}`}
                  </span>
                </span>
              </li>
            ))}
          </ul>
          {asked && picked(scan).length > 0 && <p className="mt-2 text-[11px] text-ink-3">{t("The reasons are the model's own and unverified. DYOR.")}</p>}
        </section>
      )}

      {asked && <section><AiUse record={scan} /></section>}
      <RawResponse text={scan.rawResponse} />
    </div>
  );
}
