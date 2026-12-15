import { CANCEL_PENDING_PREFIX, type AiTrailingStop, type ExternalProtection, type TrailingStopSpec } from '@mochiprep/shared';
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
