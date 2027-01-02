import { BREAKEVEN, CANCEL_PENDING_PREFIX, MIN_STAGE_PCT, type AiTrailingStages, type AiTrailingStop, type ExternalProtection, type PositionView, type StagePlan, type TrailingKind, type TrailingStage, type TrailingStopSpec, type TrailingStopView } from '@mochiprep/shared';
import { t } from './i18n';

const KIND_LABEL = { STOP_LOSS: 'SL', TAKE_PROFIT: 'TP' } as const;

export { CANCEL_PENDING_PREFIX };

/**
 * Badge text for a protection order MochiPrep does not currently manage. The owner's own OKX orders are
 * External. Our own leftover algo is not: MochiPrep is still trying to cancel it, so calling it External
 * would wrongly say it is never touched.
 */
export function externalBadgeLabel(e: ExternalProtection, shownPrice: string | null): string {
  const head = e.detail.startsWith(CANCEL_PENDING_PREFIX) ? t('Cancel pending') : t('External');
  const kind = e.kind === 'TRAILING' ? t('trail') : KIND_LABEL[e.kind];
  return `${head} ${kind}${shownPrice ? ` ${shownPrice}` : ''}`;
}

// Display only: the ratio is shown as a percent, trimmed so 0.015 reads 1.5% rather than 1.5000000000000002%.
export function trailingText(trail: TrailingStopSpec | AiTrailingStop | null): string {
  if (!trail) return t('none');
  const size = trail.kind === 'RATIO' ? `${Number((Number(trail.callback) * 100).toPrecision(10))}%` : `${trail.callback} USDT`;
  return trail.activationPrice === null ? t('{size} callback', { size }) : t('{size} callback, from {price}', { size, price: trail.activationPrice });
}

/** The stages in force, as one line. */
export const stagesText = (stages: TrailingStage[]): string => stages.map((s) => `${s.stage}: ${s.sizePct}%, ${trailingText(s)}`).join('; ');

/** The stages a model asked for, as one line. */
export function aiStagesText({ kind, stages }: AiTrailingStages): string {
  const text = ({ callback, start }: AiTrailingStages['stages'][number]) =>
    start === BREAKEVEN ? t('{size}, from break-even', { size: trailingText({ kind, callback, activationPrice: null }) }) : trailingText({ kind, callback, activationPrice: start });
  return stages.map((s, i) => `${i + 1}: ${s.sizePct}%, ${text(s)}`).join('; ');
}

/** Moves the decimal point of a plain decimal string, so a percent and a ratio convert without float math. */
export function shiftPoint(value: string, places: number): string {
  const [int = '', frac = ''] = value.trim().split('.');
  let digits = int + frac;
  let point = int.length + places;
  if (point <= 0) {
    digits = '0'.repeat(1 - point) + digits;
    point = 1;
  } else if (point > digits.length) {
    digits += '0'.repeat(point - digits.length);
  }
  const whole = digits.slice(0, point).replace(/^0+(?=\d)/, '') || '0';
  const rest = trimTrailingZeros(digits.slice(point));
  return rest ? `${whole}.${rest}` : whole;
}

/** A scan, not `/0+$/`: that regex retries from every zero of a long run and goes quadratic. */
function trimTrailingZeros(s: string): string {
  let end = s.length;
  while (end > 0 && s[end - 1] === '0') end--;
  return s.slice(0, end);
}
export const isDecimal = (v: string) => /^\d+(\.\d+)?$/.test(v.trim());

/** One trailing stop as the protection dialog edits it. A ratio is a percent here: 0.01 reads 1. */
export interface StageRow {
  /** The stage in force the row was read from. Absent on a new row. */
  stage?: number;
  /** Tells rows apart while the dialog is open: a new row has no stage to go by. */
  key?: string;
  /** That stage is already following the price. */
  active?: boolean;
  kind: TrailingKind;
  callback: string;
  sizePct: string;
  start: 'NOW' | 'BREAKEVEN' | 'PRICE';
  price: string;
}

export const NEW_ROW: StageRow = { kind: 'RATIO', callback: '', sizePct: '100', start: 'NOW', price: '' };

const rowOf = (trail: TrailingStopView, stage: number, sizePct: number): StageRow => ({
  stage,
  // An exchange reports where it would close now, not the best price it follows.
  active: trail.extreme !== null || trail.triggerPrice !== null,
  kind: trail.kind,
  callback: trail.kind === 'RATIO' ? shiftPoint(trail.callback, 2) : trail.callback,
  sizePct: String(sizePct),
  start: trail.activationPrice === null ? 'NOW' : 'PRICE',
  price: trail.activationPrice ?? '',
});

/** What trails the position now. A single trailing stop is one row that closes everything. */
export function rowsOf({ trailingStop, trailingStages = [] }: Pick<PositionView, 'trailingStop' | 'trailingStages'>): StageRow[] {
  return trailingStop ? [rowOf(trailingStop, 1, 100)] : trailingStages.map((s) => rowOf(s, s.stage, s.sizePct));
}

/** Why a row cannot be sent, or null. */
export function rowProblem(row: StageRow): string | null {
  if (!isDecimal(row.callback) || Number(row.callback) === 0) return t('Enter the callback as a positive number');
  const size = Number(row.sizePct);
  if (!Number.isInteger(size) || size < MIN_STAGE_PCT || size > 100) return t('Enter the size as a whole percent from {min} to 100', { min: MIN_STAGE_PCT });
  if (row.start === 'PRICE' && (!isDecimal(row.price) || Number(row.price) === 0)) return t('Enter the price the trailing stop starts at');
  return null;
}

function startOf(row: StageRow): StagePlan['start'] {
  if (row.start === 'NOW') return null;
  return row.start === 'BREAKEVEN' ? BREAKEVEN : row.price.trim();
}

const planOf = (row: StageRow): StagePlan => ({
  kind: row.kind,
  callback: row.kind === 'RATIO' ? shiftPoint(row.callback, -2) : row.callback.trim(),
  sizePct: Number(row.sizePct),
  start: startOf(row),
});

export const sameRow = (a: StageRow, b: StageRow): boolean => JSON.stringify(planOf(a)) === JSON.stringify(planOf(b));

/** Whether the plans need stages. One that closes everything is the ordinary trailing stop, unless it starts at break-even, which only a stage can say. */
const needsStages = ([only, ...more]: StagePlan[]): boolean => !!only && (more.length > 0 || only.sizePct !== 100 || only.start === BREAKEVEN);

export const isStaged = (rows: StageRow[]): boolean => needsStages(rows.map(planOf));

/**
 * The trailing part of a protection change. An absent key keeps what is in force, so unchanged rows
 * send nothing. `canStage` is false on an account that has no stages.
 */
export function trailingChange(rows: StageRow[], before: StageRow[], canStage: boolean): { trailingStop?: TrailingStopSpec | null; trailingStages?: StagePlan[] | null } {
  if (rows.length === before.length && rows.every((row, i) => sameRow(row, before[i]!))) return {};
  // A changed stage that already follows the price has passed its start. Asking for that price
  // again would be refused, and a stage that starts over does so from the current price.
  const plans = rows.map((row) => {
    const was = row.active ? before.find((b) => b.stage === row.stage) : undefined;
    return was && !sameRow(row, was) && row.start === 'PRICE' && row.price.trim() === was.price ? { ...planOf(row), start: null } : planOf(row);
  });
  if (canStage && needsStages(plans)) return { trailingStages: plans };
  const [only] = plans;
  const trailingStop = only ? { kind: only.kind, callback: only.callback, activationPrice: only.start } : null;
  return canStage ? { trailingStop, trailingStages: null } : { trailingStop };
}

/** Whether nothing would close the whole position from the start. */
export const lacksStop = (stopLoss: string, rows: StageRow[]): boolean =>
  stopLoss.trim() === '' && !rows.some((row) => row.start === 'NOW' && Number(row.sizePct) === 100);
