import type { RiskSettings } from '@mochiprep/shared';

/** The limits the agent form shows as numbers, where an account's lower one wins. */
const CEILINGS = ['maxLeverage', 'maxRiskPerTradePct', 'maxDailyLossPct', 'maxOpenPositions', 'maxQuoteAgeSec', 'maxNotional'] as const;
export type CeilingKey = (typeof CEILINGS)[number];

/**
 * The limits an account holds below the agent's own, with the value that applies: the smaller of
 * the two, as the server's `effective_risk` (runtime/agent_execution.rs) takes it. Display only.
 */
export function tighterCeilings(risk: RiskSettings, ceilings: RiskSettings | null | undefined): Partial<Record<keyof RiskSettings, number>> {
  if (!ceilings) return {};
  return Object.fromEntries(CEILINGS.filter((key) => ceilings[key] < risk[key]).map((key) => [key, ceilings[key]]));
}

/** Whether `to` lets more through than `from` in any ceiling, as the server's `loosens` (runtime/agent_execution.rs) finds it. */
export const raisesCeiling = (from: RiskSettings, to: RiskSettings): boolean => CEILINGS.some((key) => to[key] > from[key]);

/** The account's minimum confidence where it is above the agent's: this one is a floor, so the higher of the two applies. */
export function higherConfidence(risk: RiskSettings, ceilings: RiskSettings | null | undefined): number | undefined {
  const floor = ceilings?.minConfidence ?? 0;
  return floor > (risk.minConfidence ?? 0) ? floor : undefined;
}
