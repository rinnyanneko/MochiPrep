import type { AiDecisionData, OrderEffect, OrderSide, PositionSide } from '@mochiprep/shared';
import { currentLocale, msg, t, tc } from './i18n';
import { currentTerms, directionTerm, orderSideTerm, positionTerm } from './terms';

type AiAction = AiDecisionData['action'];

/** 開多 is one word in Chinese, where 開倉 LONG needs the space. */
const compact = () => currentTerms().direction.preset === 'local-long-short' && currentLocale() !== 'en';

const opens = (side: PositionSide) =>
  compact() ? tc('compact', 'OPEN {side}', { side: positionTerm(side) }) : t('OPEN {side}', { side: positionTerm(side) });
const closes = (side: PositionSide) =>
  compact() ? tc('compact', 'CLOSE {side}', { side: positionTerm(side) }) : t('CLOSE {side}', { side: positionTerm(side) });

/**
 * What an order or fill did, in the user's terms. A SELL closes a long or opens a short, so it is
 * named by the position it touches, never by its own side: an exit must not read as opening the
 * other way. Without an `effect` only the side is known, so only buying or selling is said.
 */
export function sideLabel(side: OrderSide, effect: OrderEffect | undefined): string {
  const term = orderSideTerm(side);
  if (!effect) return term;
  if (currentTerms().direction.preset.endsWith('buy-sell')) {
    if (effect === 'OPEN') return t('{side} · open', { side: term });
    return effect === 'CLOSE' ? t('{side} · close', { side: term }) : t('{side} · close + open', { side: term });
  }
  const opened: PositionSide = side === 'BUY' ? 'LONG' : 'SHORT';
  const closed: PositionSide = side === 'BUY' ? 'SHORT' : 'LONG';
  if (effect === 'OPEN') return opens(opened);
  return effect === 'CLOSE' ? closes(closed) : `${closes(closed)} → ${opens(opened)}`;
}

/**
 * What a paper order would do to the position held now, if it filled whole: the engine nets an order
 * against the other side first. Null when it only opens or adds, which its own side already says.
 */
export function closingEffect(order: { side: OrderSide; quantity: string | number; reduceOnly?: boolean }, held: { side: PositionSide; quantity: string } | undefined): OrderEffect | null {
  if (!held || held.side === (order.side === 'BUY' ? 'LONG' : 'SHORT')) return null;
  return order.reduceOnly || Number(order.quantity) <= Number(held.quantity) ? 'CLOSE' : 'CLOSE_AND_OPEN';
}

const ACTIONS: Record<Exclude<AiAction, PositionSide>, string> = { CLOSE: msg('CLOSE'), HOLD: msg('HOLD'), PROTECT: msg('PROTECT') };

/** An AI's action as shown. The model itself always reads and writes the English word. */
export const actionLabel = (action: AiAction): string => (action === 'LONG' || action === 'SHORT' ? directionTerm(action) : t(ACTIONS[action]));
