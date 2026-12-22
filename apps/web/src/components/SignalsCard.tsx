import { Check, TriangleAlert, X } from 'lucide-react';
import { useState } from 'react';
import type { DecisionRecord } from '@mochiprep/shared';
import { api } from '@/lib/api';
import { actionLabel } from '@/lib/effect';
import { money, price, qty } from '@/lib/format';
import { aiStagesText, trailingText } from '@/lib/protection';
import { isLiveVenue } from '@/lib/venue';
import { attempt, useApp, useDateTime, usePriceTicks, useSourceSignals } from '@/store';
import { actionTone, VenueBadge } from './trading';
import { Badge, Button, Card, CardHeader, Dialog } from './ui';
import { t } from '@/lib/i18n';

function SignalRow({ signal, tick, onExecute }: { signal: DecisionRecord; tick: string | undefined; onExecute(): void }) {
  const dateTime = useDateTime();
  const ai = signal.decision!;
  const sized = signal.risk?.sized;
  // A staged entry's stop is worked out by the risk engine, not suggested by the model.
  const stop = ai.stopLoss ?? sized?.stopLoss ?? null;
  const venue = useApp((s) => s.accounts.find((a) => a.id === signal.accountId)?.venue) ?? signal.venue;
  return (
    <div className="border-t border-line px-5 py-3" data-testid="signal-row">
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-semibold">{signal.agentName}</span>
        <Badge tone={actionTone(ai.action)}>{actionLabel(ai.action)}</Badge>
        <span className="text-[13px] font-semibold">{signal.symbol}</span>
        {venue !== 'PAPER' && <VenueBadge venue={venue} />}
        {signal.isMock && <Badge tone="info">{t('Mock AI')}</Badge>}
        <span className="ml-auto flex gap-1.5">
          <Button size="sm" variant="primary" onClick={onExecute}><Check /> {ai.action === 'CLOSE' ? t('Close position') : ai.action === 'PROTECT' ? t('Update protection') : t('Place order')}</Button>
          <Button size="sm" variant="ghost" onClick={() => attempt(() => api.post(`/signals/${signal.id}/dismiss`))}><X /> {t('Dismiss')}</Button>
        </span>
      </div>
      {sized && (
        <div className="num mt-1.5 flex flex-wrap gap-x-4 gap-y-0.5 text-xs text-ink-2">
          <span>{t('Entry ~{referencePrice}', { referencePrice: price(sized.referencePrice, signal.symbol, tick) })}</span>
          <span>SL {stop === null ? '–' : price(stop, signal.symbol, tick)}</span>
          <span>TP {ai.takeProfit === null ? '–' : price(ai.takeProfit, signal.symbol, tick)}</span>
          {ai.trailingStages && <span>{t('Trailing {detail}', { detail: aiStagesText(ai.trailingStages) })}</span>}
          <span>{t('Size {quantity}', { quantity: qty(sized.quantity) })}</span>
          <span>{t('Notional {notional}', { notional: money(sized.notional) })}</span>
          <span>{t('Risk {riskAmount}', { riskAmount: money(sized.riskAmount) })}</span>
        </div>
      )}
      {ai.action === 'PROTECT' && (
        <div className="num mt-1.5 flex flex-wrap gap-x-4 gap-y-0.5 text-xs text-ink-2">
          <span>{t('New SL {price}', { price: ai.stopLoss === null ? t('none') : price(ai.stopLoss, signal.symbol, tick) })}</span>
          <span>{t('New TP {price}', { price: ai.takeProfit === null ? t('none') : price(ai.takeProfit, signal.symbol, tick) })}</span>
          {ai.trailingStop !== undefined && <span>{t('Trailing {detail}', { detail: ai.trailingStop === null ? t('removed') : trailingText(ai.trailingStop) })}</span>}
        </div>
      )}
      <p className="mt-1 line-clamp-2 text-xs text-ink-3">{ai.reason.replace(/^\[DEMO[^\]]*\]\s*/, '')}</p>
      <p className="mt-0.5 text-[11px] text-ink-3">{t('Confidence {confidence}% (uncalibrated) · expires {signalExpiresAt}', { confidence: (ai.confidence * 100).toFixed(0), signalExpiresAt: dateTime(signal.signalExpiresAt) })}</p>
    </div>
  );
}

export function SignalsCard() {
  const signals = useSourceSignals();
  const accounts = useApp((s) => s.accounts);
  // One load of the exchanges' ticks for every row.
  const tickOf = usePriceTicks();
  const toast = useApp((s) => s.toast);
  const [confirming, setConfirming] = useState<DecisionRecord | null>(null);
  const [busy, setBusy] = useState(false);

  const run = async (signal: DecisionRecord) => {
    setBusy(true);
    const result = await attempt(() => api.post<DecisionRecord>(`/signals/${signal.id}/execute`));
    setBusy(false);
    setConfirming(null);
    if (!result) return;
    if (result.outcome === 'EXECUTED') useApp.setState({ lastFillAt: Date.now() });
    const failed = result.outcome === 'RISK_REJECTED' || result.outcome === 'ORDER_REJECTED' || result.outcome === 'SIGNAL_EXPIRED';
    toast(failed ? 'error' : 'info', result.outcomeDetail ?? t('Done'));
  };

  const onExecute = (signal: DecisionRecord) => {
    const venue = accounts.find((a) => a.id === signal.accountId)?.venue;
    if (venue === 'PAPER') void run(signal);
    else setConfirming(signal);
  };

  if (signals.length === 0) return null;
  return (
    <Card data-testid="signals-card">
      <CardHeader title={t('AI suggestions ({length})', { length: signals.length })} description={t('Size and risk are checked again at current prices when you accept. AI output can be wrong. DYOR.')} />
      {signals.map((signal) => <SignalRow key={signal.id} signal={signal} tick={tickOf(signal.accountId, signal.symbol)} onExecute={() => onExecute(signal)} />)}
      <Dialog open={confirming !== null} onOpenChange={() => setConfirming(null)} title={confirming?.decision ? `${actionLabel(confirming.decision.action)} ${confirming.symbol}?` : ''} description={t('The order is sized again at current prices, so it can differ from the suggestion.')}>
        {isLiveVenue(confirming?.venue) && (
          <p className="mb-3 flex items-start gap-2 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down">
            <TriangleAlert className="mt-0.5 size-4 shrink-0" /> {t('This places a real order with real money. It cannot be undone.')}
          </p>
        )}
        <div className="flex justify-end gap-2">
          <Button onClick={() => setConfirming(null)}>{t('Cancel')}</Button>
          <Button variant="danger" disabled={busy} onClick={() => confirming && run(confirming)}>{isLiveVenue(confirming?.venue) ? t('Place real order') : t('Place order')}</Button>
        </div>
      </Dialog>
    </Card>
  );
}
