import { TriangleAlert } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { ARM_PHRASE, DEFAULT_LIVE_LIMITS, type ExchangeStatus, type RiskSettings } from '@mochiprep/shared';
import { api } from '@/lib/api';
import { raisesCeiling, type CeilingKey } from '@/lib/ceilings';
import { finishSave, trackOpen } from '@/lib/dialogSave';
import { t } from '@/lib/i18n';
import { isLiveVenue } from '@/lib/venue';
import { attempt, useApp, type AccountView } from '@/store';
import { Button, Dialog, Field, Input } from './ui';

/** The inputs of an account's ceilings, as the connect form and the ceilings dialog share them. */
export function CeilingFields({ limits, disabled, onChange }: Readonly<{ limits: RiskSettings; disabled: boolean; onChange(limits: RiskSettings): void }>) {
  const limit = (label: string, key: CeilingKey, about?: { hint: string; className: string }) => (
    <Field label={label} {...about}>
      <Input type="number" min={0} step="any" disabled={disabled} value={limits[key]} onChange={(e) => onChange({ ...limits, [key]: Number(e.target.value) })} />
    </Field>
  );
  return (
    <div className="grid grid-cols-2 gap-3 sm:grid-cols-3">
      {limit(t('Max per order (USDT)'), 'maxNotional')}
      {limit(t('Max leverage (x)'), 'maxLeverage')}
      {limit(t('Max daily loss (%)'), 'maxDailyLossPct')}
      {limit(t('Max positions'), 'maxOpenPositions')}
      {limit(t('Risk per trade (%)'), 'maxRiskPerTradePct', { hint: t('Agents only: how much of the equity a trade may lose at its stop loss. It decides how large their positions are.'), className: 'col-span-2' })}
      {limit(t('Max quote age (s)'), 'maxQuoteAgeSec', { hint: t('New positions are refused when the price is older than this.'), className: 'col-span-2 sm:col-span-3' })}
    </div>
  );
}

/** A change in the making: the ceilings it began from, what the owner made of them, and the phrase typed for those. */
export interface CeilingEdit {
  shown: RiskSettings;
  limits: RiskSettings;
  phrase: string;
}

/** Both come from the server, which writes the fields in one order. */
const same = (a: RiskSettings, b: RiskSettings) => JSON.stringify(a) === JSON.stringify(b);

const startFrom = (limits: RiskSettings): CeilingEdit => ({ shown: limits, limits, phrase: '' });

/** `edit`, unless the account has other ceilings by now than it began from: then a fresh one. */
export const editFor = (edit: CeilingEdit, limits: RiskSettings): CeilingEdit => (same(edit.shown, limits) ? edit : startFrom(limits));

/**
 * A change to the ceilings of `account`, or to the starting ones of an account yet to be connected
 * (null). It starts over when the account gets other ceilings, and `resets` counts how often.
 */
export function useCeilingEdit(account: ExchangeStatus | null, busy: boolean) {
  const limits = useApp((s) => s.exchange.find((e) => e.accountId === account?.accountId)?.limits) ?? account?.limits ?? DEFAULT_LIVE_LIMITS;
  const [typed, setTyped] = useState(() => startFrom(account?.limits ?? DEFAULT_LIVE_LIMITS));
  const [resets, setResets] = useState(0);
  // While a save is out, the status may already show what it wrote: that is no change by another.
  const edit = busy ? typed : editFor(typed, limits);
  // Dropped for good: a draft and its phrase must not come back if the earlier ceilings do.
  if (edit !== typed) {
    setTyped(edit);
    setResets(resets + 1);
  }
  return { edit, setEdit: setTyped, resets };
}

/** Says that a change made elsewhere dropped the edit. Keyed, so a screen reader announces each one. */
export function CeilingsChanged({ resets }: Readonly<{ resets: number }>) {
  if (resets === 0) return null;
  return (
    <p key={resets} role="alert" className="mb-3 rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn" data-testid="ceilings-changed">
      {t("This account's ceilings changed while this was open. These are the ones it has now. Make your change again.")}
    </p>
  );
}

/** The server takes the phrase to raise a ceiling of an armed real account: it was typed for the lower ones. */
const takesPhrase = (status: ExchangeStatus, edit: CeilingEdit) => isLiveVenue(status.venue) && status.armed && raisesCeiling(edit.shown, edit.limits);

/**
 * Saves the change. When the server refuses, the account may have other ceilings by now, so its
 * status is read anew before the refusal is passed on.
 */
export async function putCeilings(status: ExchangeStatus, edit: CeilingEdit) {
  const { limits, shown, phrase } = edit;
  try {
    return await api.put<AccountView>(`/accounts/${status.accountId}/limits`, { limits, shown, ...(takesPhrase(status, edit) && { confirmation: phrase }) });
  } catch (error) {
    await useApp.getState().refresh(['exchange']);
    throw error;
  }
}

/** The dialog's inputs and texts, without the dialog around them. While a save is out they take no edit: closing after it would drop one. */
export function CeilingsForm({ status, edit, resets = 0, busy, onEdit, onSave, onClose }: Readonly<{
  status: ExchangeStatus;
  edit: CeilingEdit;
  resets?: number;
  busy: boolean;
  onEdit(edit: CeilingEdit): void;
  onSave(): void;
  onClose(): void;
}>) {
  const phraseNeeded = takesPhrase(status, edit);
  return (
    <>
      <CeilingsChanged resets={resets} />
      {/* The phrase was typed for the ceilings on screen, so it goes with any other change to them. */}
      <CeilingFields limits={edit.limits} disabled={busy} onChange={(limits) => onEdit({ ...edit, limits, phrase: '' })} />
      {phraseNeeded && (
        <div className="mt-4" data-testid="ceilings-phrase">
          <p className="mb-3 flex items-start gap-2 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down">
            <TriangleAlert className="mt-0.5 size-4 shrink-0" />
            {t('This account is armed, so a higher ceiling applies to real orders at once.')}
          </p>
          <Field label={t('Type {phrase} to confirm', { phrase: ARM_PHRASE })}>
            <Input autoComplete="off" disabled={busy} value={edit.phrase} onChange={(e) => onEdit({ ...edit, phrase: e.target.value })} />
          </Field>
        </div>
      )}
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onClose}>{t('Cancel')}</Button>
        <Button variant={phraseNeeded ? 'danger' : 'primary'} disabled={busy || same(edit.limits, edit.shown) || (phraseNeeded && edit.phrase !== ARM_PHRASE)} onClick={onSave}>{t('Save')}</Button>
      </div>
    </>
  );
}

/**
 * Changes an account's ceilings, connected or not, without its key. `opened` is the account as the
 * owner clicked it; the dialog follows it from there.
 */
export function CeilingsDialog({ status: opened, onClose }: Readonly<{ status: ExchangeStatus; onClose(): void }>) {
  const status = useApp((s) => s.exchange.find((e) => e.accountId === opened.accountId)) ?? opened;
  const [busy, setBusy] = useState(false);
  const { edit, setEdit, resets } = useCeilingEdit(opened, busy);
  // A save that finishes after this dialog closed must not close the next one the owner opened.
  const open = useRef(true);
  useEffect(() => trackOpen(open), []);
  const close = () => {
    open.current = false;
    onClose();
  };
  const save = () => finishSave(open, () => attempt(() => putCeilings(status, edit)), setBusy, close);
  return (
    <Dialog open onOpenChange={close} title={t('Ceilings of {name}', { name: status.name })} description={t('Enforced on every order from you or any agent, from the next one on. Open positions and orders stay as they are.')} wide>
      <CeilingsForm status={status} edit={edit} resets={resets} busy={busy} onEdit={setEdit} onSave={save} onClose={close} />
    </Dialog>
  );
}
