/**
 * Shared domain vocabulary. All money/price/quantity values that feed accounting are decimal
 * strings. Candle OHLCV stays numeric because it only feeds charts and indicators, never the ledger.
 */

/** Only CRYPTO_PERP has a calculation model today; the others mark the extension point. */
export type MarketType = 'CRYPTO_PERP' | 'CRYPTO_SPOT' | 'FOREX' | 'CFD';

export interface InstrumentSpecification {
  symbol: string;
  marketType: MarketType;
  baseCurrency: string;
  quoteCurrency: string;
  settlementCurrency: string;
  /** Base units per contract. Simulated quantities are in base units, so this is 1 here. */
  contractSize: string;
  quantityStep: string;
  minQuantity: string;
  priceTick: string;
  maxLeverage: number;
  maintenanceMarginRate: string;
  fundingIntervalHours: number;
  /** Base units per OKX contract. Orders are sent in contracts, so this must match OKX exactly. */
  venueContractValue: string;
  /** Smallest contract increment on OKX. */
  venueLotSize: string;
  /** What the price follows, from the exchange's own field. Absent means crypto. */
  assetKind?: AssetKind;
}

/** Stocks and ETFs are one kind: OKX and Binance do not tell them apart. */
export type AssetKind = 'CRYPTO' | 'EQUITY' | 'COMMODITY';

/**
 * Always available, and the only pairs on the replay tape: the ten largest coins by market cap
 * that OKX lists as USDT perpetuals, stablecoins left out (2026-11-22). Mirrors the Rust list.
 */
export const DEFAULT_SYMBOLS = [
  'BTCUSDT',
  'ETHUSDT',
  'BNBUSDT',
  'XRPUSDT',
  'SOLUSDT',
  'TRXUSDT',
  'HYPEUSDT',
  'ZECUSDT',
  'DOGEUSDT',
  'LINKUSDT',
] as const;
export type DefaultSymbol = (typeof DEFAULT_SYMBOLS)[number];
/** A registered instrument symbol, such as DOGEUSDT. Users can add pairs, so this is open. */
export type SymbolId = string;

/** quantityStep is OKX's ctVal x lotSz. */
const perp = (
  base: string,
  quantityStep: string,
  priceTick: string,
  maxLeverage: number,
  venueContractValue: string,
  venueLotSize: string,
): InstrumentSpecification => ({
  symbol: `${base}USDT`,
  marketType: 'CRYPTO_PERP',
  baseCurrency: base,
  quoteCurrency: 'USDT',
  settlementCurrency: 'USDT',
  contractSize: '1',
  quantityStep,
  minQuantity: quantityStep,
  priceTick,
  maxLeverage,
  maintenanceMarginRate: '0.005',
  fundingIntervalHours: 8,
  venueContractValue,
  venueLotSize,
});

/** Copied from OKX's public SWAP instrument list on 2026-11-22 (ctVal, lotSz, tickSz, lever). */
export const INSTRUMENTS: Record<SymbolId, InstrumentSpecification> = {
  BTCUSDT: perp('BTC', '0.0001', '0.1', 100, '0.01', '0.01'),
  ETHUSDT: perp('ETH', '0.001', '0.01', 100, '0.1', '0.01'),
  BNBUSDT: perp('BNB', '0.01', '0.01', 50, '0.01', '1'),
  XRPUSDT: perp('XRP', '1', '0.0001', 100, '100', '0.01'),
  SOLUSDT: perp('SOL', '0.01', '0.01', 100, '1', '0.01'),
  TRXUSDT: perp('TRX', '10', '0.00001', 50, '1000', '0.01'),
  HYPEUSDT: perp('HYPE', '0.1', '0.001', 50, '0.1', '1'),
  ZECUSDT: perp('ZEC', '0.01', '0.01', 75, '0.01', '1'),
  DOGEUSDT: perp('DOGE', '10', '0.00001', 50, '1000', '0.01'),
  LINKUSDT: perp('LINK', '0.1', '0.001', 50, '1', '0.1'),
};

export const isDefaultSymbol = (symbol: SymbolId) => (DEFAULT_SYMBOLS as readonly string[]).includes(symbol);

export const listSymbols = (): SymbolId[] => Object.keys(INSTRUMENTS);

export function registerInstrument(spec: InstrumentSpecification) {
  INSTRUMENTS[spec.symbol] = spec;
}

export function unregisterInstrument(symbol: SymbolId) {
  if (!isDefaultSymbol(symbol)) delete INSTRUMENTS[symbol];
}

/** REPLAY = deterministic synthetic tape, LIVE = real public market data. */
export type DataSource = 'REPLAY' | 'LIVE';

export const TIMEFRAMES = ['1m', '5m', '15m', '1h', '4h'] as const;
export type Timeframe = (typeof TIMEFRAMES)[number];
export const TIMEFRAME_MS: Record<Timeframe, number> = {
  '1m': 60_000,
  '5m': 300_000,
  '15m': 900_000,
  '1h': 3_600_000,
  '4h': 14_400_000,
};

export interface Candle {
  /** Bar open time, ms since epoch. */
  time: number;
  open: number;
  high: number;
  low: number;
  close: number;
  volume: number;
  /** False for the bar still forming. Agents only ever see closed bars. */
  closed: boolean;
}

export interface Quote {
  source: DataSource;
  symbol: SymbolId;
  bid: string;
  ask: string;
  last: string;
  mark: string;
  /** True when the venue gave no mark price and `mark` falls back to the bid/ask mid. */
  markEstimated: boolean;
  fundingRate: string | null;
  nextFundingTime: number | null;
  /** Market timestamp of this quote, ms. */
  ts: number;
}

export type ConnectionState = 'CONNECTED' | 'CONNECTING' | 'DEGRADED' | 'DISCONNECTED' | 'OFFLINE_REPLAY';

export interface FeedStatus {
  source: DataSource;
  provider: string;
  state: ConnectionState;
  lastMessageAt: number | null;
  detail?: string;
}

export type OrderSide = 'BUY' | 'SELL';
export type OrderType = 'MARKET' | 'LIMIT' | 'STOP_MARKET' | 'TAKE_PROFIT_MARKET' | 'TRAILING_STOP_MARKET';

/** RATIO: the callback is a fraction of the extreme price. SPREAD: it is a price distance. */
export type TrailingKind = 'RATIO' | 'SPREAD';

export interface TrailingStopSpec {
  kind: TrailingKind;
  callback: string;
  /** The stop only starts trailing once the last price reaches this; null = active at once. */
  activationPrice: string | null;
}

/** One stage of a staged trailing stop as it is asked for. `start`: null is at once. */
export interface StagePlan {
  kind: TrailingKind;
  callback: string;
  sizePct: number;
  start: string | null;
}

/** `StagePlan.start` for the price at which stage 1 has locked in a small profit after costs. */
export const BREAKEVEN = 'BREAKEVEN';
export const MAX_TRAILING_STAGES = 5;
export const MIN_STAGE_PCT = 10;

/** One stage in force. A stage that has filled leaves a gap in the numbers. */
export interface TrailingStage extends TrailingStopSpec {
  stage: number;
  sizePct: number;
}

/** What a position is protected by. Null means that leg is not set. */
export interface Protection {
  stopLoss: string | null;
  takeProfit: string | null;
  trailingStop: TrailingStopSpec | null;
  /** Several trailing stops at once, instead of `trailingStop`. Absent when there are none. */
  trailingStages?: TrailingStage[];
}

export interface TrailingStopView extends TrailingStopSpec {
  /** Highest (long) or lowest (short) last price since activation; null until active. */
  extreme: string | null;
  /** Current trigger price; null until active. */
  triggerPrice: string | null;
}

export interface TrailingStageView extends TrailingStopView {
  stage: number;
  sizePct: number;
  /** What this stage closes, in the base currency. */
  quantity: string;
}

/**
 * A protective order on the exchange that MochiPrep does not manage: the owner's own, or one of
 * MochiPrep's whose cancel has not gone through yet (its detail starts with CANCEL_PENDING_PREFIX).
 */
export interface ExternalProtection {
  kind: 'STOP_LOSS' | 'TAKE_PROFIT' | 'TRAILING';
  triggerPrice: string | null;
  detail: string;
}

/** Prefixed onto the detail of MochiPrep's own algo whose cancel has not gone through yet. */
export const CANCEL_PENDING_PREFIX = 'ours, cancel pending:';

/** Bounds shared by the risk engine and engine validation, so both refuse the same callbacks. */
export const TRAILING_LIMITS = { minRatio: '0.001', maxRatio: '0.3', maxSpreadFraction: '0.3' } as const;
export type OrderStatus = 'OPEN' | 'FILLED' | 'CANCELED' | 'REJECTED';
export type PositionSide = 'LONG' | 'SHORT';
/**
 * What an order or fill does to the position, which `side` alone cannot say: a SELL closes a long or
 * opens a short. CLOSE_AND_OPEN is one fill that closes a position and opens the other way.
 */
export type OrderEffect = 'OPEN' | 'CLOSE' | 'CLOSE_AND_OPEN';

export interface OrderRequest {
  accountId: string;
  /** Idempotency key, unique per account. Replays return the original order. */
  clientOrderId: string;
  symbol: SymbolId;
  side: OrderSide;
  type: 'MARKET' | 'LIMIT';
  quantity: string;
  price?: string | null;
  leverage: number;
  reduceOnly?: boolean;
  /** Required for a new OKX reduce-only order. Identifies the selected isolated position. */
  positionId?: string;
  stopLoss?: string | null;
  takeProfit?: string | null;
  trailingStop?: TrailingStopSpec | null;
  agentId?: string | null;
  decisionId?: string | null;
}

export interface Order {
  id: string;
  accountId: string;
  clientOrderId: string;
  symbol: SymbolId;
  side: OrderSide;
  type: OrderType;
  quantity: string;
  /** Limit price for LIMIT orders. */
  price: string | null;
  /** Trigger for STOP_MARKET / TAKE_PROFIT_MARKET. */
  triggerPrice: string | null;
  leverage: number;
  reduceOnly: boolean;
  /** Marks protection. Paper protection covers the remaining position, while OKX protection has an explicit quantity. */
  closePosition: boolean;
  status: OrderStatus;
  filledQuantity: string;
  avgFillPrice: string | null;
  /** Margin and fee held back while a resting opening order waits. */
  reservedMargin: string;
  attachedStopLoss: string | null;
  attachedTakeProfit: string | null;
  /** Set on a TRAILING_STOP_MARKET order. */
  trailingKind: TrailingKind | null;
  trailingCallback: string | null;
  trailingActivationPrice: string | null;
  /** Best last price seen since activation. Stored, so a restart does not reset the trail. */
  trailingExtreme: string | null;
  /** Trailing stop to arm when this entry order fills. */
  attachedTrailingStop: TrailingStopSpec | null;
  rejectReason: string | null;
  /** OKX ordId once the exchange has acknowledged the order. */
  exchangeOrderId: string | null;
  agentId: string | null;
  decisionId: string | null;
  createdAt: number;
  updatedAt: number;
  /** Derived by the order and fill reads. Absent when the records do not settle it: then only `side` is known. */
  effect?: OrderEffect;
  /**
   * Set only by the orders read, on a take profit or trailing stop an exchange that places
   * protection after the fill (Binance) does not hold yet: it is sent once its entry is done and
   * each fill's stop has been sent. Absent on every other row.
   */
  waitsForStop?: true;
}

export interface OrderResult {
  order: Order;
  fills: Fill[];
  /** True when the idempotency key matched an earlier order and nothing was executed. */
  duplicate: boolean;
}

export interface Fill {
  id: string;
  orderId: string;
  accountId: string;
  symbol: SymbolId;
  side: OrderSide;
  quantity: string;
  price: string;
  fee: string;
  realizedPnl: string;
  liquidity: 'MAKER' | 'TAKER' | 'LIQUIDATION';
  ts: number;
  /** Derived by the order and fill reads. Absent when the records do not settle it: then only `side` is known. */
  effect?: OrderEffect;
}

export interface Position {
  id: string;
  accountId: string;
  symbol: SymbolId;
  side: PositionSide;
  quantity: string;
  entryPrice: string;
  leverage: number;
  /** Isolated margin currently committed. */
  margin: string;
  liquidationPrice: string;
  status: 'OPEN' | 'CLOSED' | 'LIQUIDATED';
  realizedPnl: string;
  feesPaid: string;
  /** Positive = paid, negative = received. */
  fundingPaid: string;
  maxQuantity: string;
  exitPrice: string | null;
  lastFundingTime: number;
  openedAt: number;
  closedAt: number | null;
}

/**
 * A closed position as the exchange itself reports it, on an exchange account. Null is what the exchange does not
 * report. Bybit gives one per closing order, not per position.
 */
export interface ExchangeClosedPosition {
  id: string;
  accountId: string;
  symbol: SymbolId;
  side: PositionSide | null;
  maxQuantity: string | null;
  entryPrice: string | null;
  exitPrice: string | null;
  /** Before fees and funding. */
  realizedPnl: string | null;
  feesPaid: string | null;
  /** Positive = paid, negative = received. */
  fundingPaid: string | null;
  /** The exchange's own result, a liquidation penalty included. */
  netPnl: string;
  status: 'CLOSED' | 'PARTLY_CLOSED' | 'LIQUIDATED' | 'PARTLY_LIQUIDATED' | 'AUTO_DELEVERAGED';
  closedAt: number;
}

export interface PositionView extends Position {
  marginMode?: string;
  closeSupported?: boolean;
  markPrice: string | null;
  unrealizedPnl: string;
  stopLoss: string | null;
  takeProfit: string | null;
  trailingStop: TrailingStopView | null;
  /** Absent when there are none. */
  trailingStages?: TrailingStageView[];
  externalProtection: ExternalProtection[];
}

export interface PaperAccountConfig {
  takerFeeRate: string;
  makerFeeRate: string;
  /** Fixed slippage on market fills, basis points. */
  slippageBps: string;
  /** Extra slippage, basis points per 1,000,000 USDT of notional. */
  impactBpsPerMillion: string;
}

export const DEFAULT_ACCOUNT_CONFIG: PaperAccountConfig = {
  takerFeeRate: '0.0005',
  makerFeeRate: '0.0002',
  slippageBps: '1',
  impactBpsPerMillion: '5',
};

/** PAPER is simulated locally. `<EXCHANGE>_DEMO` uses that exchange's virtual funds. `<EXCHANGE>_LIVE` is real money. */
export type AccountVenue = 'PAPER' | 'OKX_DEMO' | 'OKX_LIVE' | 'BYBIT_DEMO' | 'BYBIT_LIVE' | 'BINANCE_DEMO' | 'BINANCE_LIVE';

export interface PaperAccount {
  id: string;
  name: string;
  source: DataSource;
  venue: AccountVenue;
  /** The exchange whose prices and contracts a paper account trades, by its lowercase id. Absent: OKX, or the venue's own. */
  marketExchange?: string;
  exchangeUid: string | null;
  /** The main account's uid, only for a sub-account whose exchange reports it (OKX, Bybit; Binance cannot). Never the account's own uid. */
  masterUid?: string;
  /** The group name the owner gave this exchange account; it wins over the main account when grouping. */
  groupLabel?: string;
  /** Hard ceilings on every order for an exchange account, whoever places it. */
  liveLimits: RiskSettings | null;
  isDemo: boolean;
  initialBalance: string;
  walletBalance: string;
  usedMargin: string;
  realizedPnl: string;
  feesPaid: string;
  /** Positive = paid, negative = received. */
  fundingPaid: string;
  config: PaperAccountConfig;
  createdAt: number;
}

export interface AccountBalance {
  accountId: string;
  initialBalance: string;
  walletBalance: string;
  availableBalance: string;
  usedMargin: string;
  orderMargin: string;
  equity: string;
  realizedPnl: string;
  unrealizedPnl: string;
  feesPaid: string;
  fundingPaid: string;
}

export type LedgerEventType =
  | 'DEPOSIT'
  | 'TRADE_FEE'
  | 'REALIZED_PNL'
  | 'FUNDING'
  | 'LIQUIDATION_PENALTY'
  | 'MARGIN_LOCK'
  | 'MARGIN_RELEASE';

export interface LedgerEvent {
  seq: number;
  id: string;
  accountId: string;
  type: LedgerEventType;
  /** Signed change to wallet balance. */
  amount: string;
  /** Signed change to used margin. */
  marginDelta: string;
  walletAfter: string;
  symbol: SymbolId | null;
  orderId: string | null;
  fillId: string | null;
  positionId: string | null;
  memo: string;
  ts: number;
}

export interface EquityPoint {
  accountId: string;
  ts: number;
  equity: string;
  wallet: string;
  unrealized: string;
}

export interface RiskSettings {
  maxLeverage: number;
  maxRiskPerTradePct: number;
  maxDailyLossPct: number;
  maxOpenPositions: number;
  requireStopLoss: boolean;
  /** Market data older than this blocks new positions. */
  maxQuoteAgeSec: number;
  maxNotional: number;
  /**
   * New positions need the model to state at least this confidence, 0 to 1. Absent or 0 is off.
   * Exits and protection are never held back by it.
   */
  minConfidence?: number;
  /**
   * New positions exit by a trailing stop with an activation price instead of a take profit, and
   * PROTECT cannot set a new take profit. Turns trailing stops on for the agent. Absent is off.
   */
  trailInsteadOfTakeProfit?: boolean;
  /** New positions exit by several trailing stops at once. Never together with the one above. Absent is off. */
  stagedTrailingExit?: StagedExit;
}

export interface StagedExit {
  /** 1 to MAX_TRAILING_STAGES. */
  count: number;
  /** True: exactly `count` stages. False: 1 to `count`, the agent's choice. */
  exact: boolean;
}

export const DEFAULT_RISK_SETTINGS: RiskSettings = {
  maxLeverage: 3,
  maxRiskPerTradePct: 0.5,
  maxDailyLossPct: 2,
  maxOpenPositions: 2,
  requireStopLoss: true,
  maxQuoteAgeSec: 30,
  maxNotional: 100_000,
};

export interface RiskCheck {
  id: string;
  label: string;
  passed: boolean;
  detail: string;
}

export interface SizedTrade {
  quantity: string;
  leverage: number;
  notional: string;
  margin: string;
  riskAmount: string;
  referencePrice: string;
  estimatedLiquidationPrice: string;
  /** The fixed stop worked out for a staged entry, whose proposal gives none. */
  stopLoss?: string;
}

export interface RiskResult {
  approved: boolean;
  checks: RiskCheck[];
  rejectionReasons: string[];
  sized: SizedTrade | null;
}

export const AGENT_STATUSES = ['IDLE', 'ANALYZING', 'WAITING', 'EXECUTING', 'PAUSED', 'ERROR'] as const;
export type AgentStatus = (typeof AGENT_STATUSES)[number];

/** AUTO places approved orders itself. SIGNAL suggests them and waits for the user. */
export type ExecutionMode = 'AUTO' | 'SIGNAL';

export interface NewsSource {
  id: string;
  name: string;
  url: string;
  enabled: boolean;
  builtIn: boolean;
}

/** A headline from a third party. Untrusted: it may be wrong, stale, or written to manipulate. */
export interface NewsItem {
  id: string;
  source: string;
  title: string;
  url: string;
  publishedAt: number;
}

/** Results in USDT, after fees and funding. */
export interface TradeSummary {
  trades: number;
  winRatePct: number;
  netPnl: string;
  averageWin: string | null;
  averageLoss: string | null;
  medianMinutesHeld: number;
}

export interface PastTrades {
  /** Estimates, in percent of the price. */
  costs: { takerFeePct: number; roundTripFeePct: number; roundTripCostPct: number };
  /** How many closed positions the rest is about, at most the newest 30. */
  closedTrades: number;
  /** Null while there are too few trades to judge by. */
  summary: TradeSummary | null;
  long: TradeSummary | null;
  short: TradeSummary | null;
  recent: { side: 'LONG' | 'SHORT'; minutesHeld: number; netPnl: string }[];
}

/** How an agent that chooses its own pairs (AUTO) looks for them. */
export interface AutoPairsSettings {
  maxPairs: number;
  /** How long it keeps what a scan found. */
  scanHours: 1 | 4 | 12 | 24;
  /** Pairs a scan never picks. */
  exclude: SymbolId[];
}

export interface AutoPairs extends AutoPairsSettings {
  /** Null: due now, with the next cycle. */
  nextScanAt: number | null;
  /** Scans that failed in a row. */
  failures: number;
  /** Dropped pairs that still have a position or an order: the agent only closes or protects these. */
  leaving: SymbolId[];
  /** Why the last scan failed. */
  problem: string | null;
}

export interface Agent {
  id: string;
  name: string;
  providerId: string;
  model: string;
  /** The first of `symbols`; empty for an AUTO agent that has none now. */
  symbol: SymbolId;
  /** Every pair the agent trades, in the order picked. One model call decides them all. */
  symbols: SymbolId[];
  /** Set for an agent that chooses its own pairs. */
  autoPairs?: AutoPairs;
  timeframe: Timeframe;
  strategy: string;
  accountId: string;
  risk: RiskSettings;
  intervalSec: number;
  executionMode: ExecutionMode;
  /** Live data only: the replay tape is synthetic, so real headlines would not match it. */
  useNews: boolean;
  /** Owner's switch: may this agent set or change a trailing stop. Off for existing agents. */
  allowTrailingStop: boolean;
  /** Owner's switch: is the model shown this agent's own closed trades and the trading costs. Absent when off. */
  learnFromTrades?: boolean;
  status: AgentStatus;
  /** True while the schedule is armed. Always false after a backend restart. */
  running: boolean;
  nextRunAt: number | null;
  lastRunAt: number | null;
  statusDetail: string | null;
  consecutiveErrors: number;
  isDemo: boolean;
  createdAt: number;
}

/** What a scan did with one pair, and why. */
export interface PairChange {
  symbol: SymbolId;
  /** LEAVING: dropped, and still held, so it goes once it is flat. SKIPPED: picked, and could not be used. */
  change: 'ADDED' | 'KEPT' | 'LEAVING' | 'DROPPED' | 'SKIPPED';
  /** From the model for a pair it picked, otherwise from the core. */
  reason: string;
}

/** `GET /api/agents/{id}/scans`: one look of an AUTO agent for its pairs. */
export interface PairScan extends Pick<DecisionRecord, 'model' | 'rawResponse' | 'latencyMs' | 'inputTokens' | 'outputTokens' | 'estimatedCost'> {
  id: string;
  agentId: string;
  ts: number;
  trigger: 'SCHEDULE' | 'RUN_ONCE' | 'SCAN_NOW';
  /** NO_SLOTS: what it holds fills its maximum, so nothing was looked at. */
  outcome: 'PICKED' | 'NO_PAIRS' | 'NO_SLOTS' | 'FAILED' | 'STOPPED';
  /** Why it failed. */
  detail: string | null;
  /** How many pairs the exchange has, how many passed the filter, and how many the model was shown. */
  market: number;
  passed: number;
  looked: number;
  maxPairs: number | null;
  changes: PairChange[];
  /** Null: due with the next cycle. */
  nextScanAt: number | null;
  providerKind: ProviderKind | null;
}

/** How risky a template's author calls it. A label to choose by: the risk settings are what limits an agent. */
export type RiskLevel = 'LOW' | 'MEDIUM' | 'HIGH';

/** The agent form settings a template saves. Provider, model, symbol and account belong to the agent. */
export interface AgentTemplateFields {
  name: string;
  description: string;
  strategy: string;
  timeframe: Timeframe;
  intervalSec: number;
  executionMode: ExecutionMode;
  risk: RiskSettings;
  useNews: boolean;
  allowTrailingStop: boolean;
  learnFromTrades: boolean;
  /** Null when the owner has not said. */
  riskLevel: RiskLevel | null;
}

/**
 * A saved set of agent form settings. Applying one only pre-fills the new-agent form: the agent
 * is still validated on creation, and every order still passes the risk engine.
 * Built-ins are read-only (duplicate to edit); deleting one hides it until restored.
 */
export interface AgentTemplate extends AgentTemplateFields {
  id: string;
  builtIn: boolean;
  /** Null for built-ins, which are defined by the app rather than saved. */
  createdAt: number | null;
  updatedAt: number | null;
}

/** MOCK only appears on a provider row left from before the mock AI was removed; it cannot run. */
export type ProviderKind = 'MOCK' | 'OPENAI_COMPATIBLE' | 'OPENAI' | 'ANTHROPIC' | 'GEMINI' | 'DEEPSEEK' | 'OPENCODE' | 'OPENROUTER';

export interface ProviderConfig {
  id: string;
  name: string;
  kind: ProviderKind;
  baseUrl: string | null;
  defaultModel: string;
  /** User-entered list prices for cost estimates; null = unknown, so no estimate is shown. */
  inputPricePerMTok: number | null;
  outputPricePerMTok: number | null;
  /** Sent with every request, for gateways that need them. Values may be secret. */
  extraHeaders?: Record<string, string>;
  createdAt: number;
}

export interface ProviderView extends Omit<ProviderConfig, 'extraHeaders'> {
  /** Names only: header values can hold credentials, so they never leave the backend. */
  headerNames: string[];
  /** Whether a key is saved. The key itself is never returned. */
  hasKey: boolean;
  requiresKey: boolean;
}

export type DecisionOutcome =
  | 'HOLD'
  | 'ANALYSIS_ONLY'
  | 'SIGNAL'
  | 'SIGNAL_DISMISSED'
  | 'SIGNAL_EXPIRED'
  | 'EXECUTED'
  | 'ORDER_PLACED'
  | 'ORDER_REJECTED'
  | 'RISK_REJECTED'
  | 'INVALID_OUTPUT'
  | 'AI_ERROR'
  | 'DATA_ERROR';

/** A trailing stop as the model writes it: numbers, converted to decimal strings before use. */
export interface AiTrailingStop {
  kind: TrailingKind;
  callback: number;
  activationPrice: number | null;
}

/** A staged agent's trailing stops as the model writes them. A null start is at once. */
export interface AiTrailingStages {
  kind: TrailingKind;
  stages: { callback: number; sizePct: number; start: number | 'BREAKEVEN' | null }[];
}

export interface AiDecisionData {
  symbol: string;
  /** PROTECT sets the full protection of the open position: a value sets a leg, null removes it. */
  action: 'LONG' | 'SHORT' | 'CLOSE' | 'HOLD' | 'PROTECT';
  orderType: 'MARKET' | 'LIMIT';
  entryPrice: number | null;
  stopLoss: number | null;
  takeProfit: number | null;
  reason: string;
  confidence: number;
  expiresAt: string | null;
  /** Absent keeps the current trailing stop (or none); null removes it. */
  trailingStop?: AiTrailingStop | null;
  /** Only from an agent with a staged exit. */
  trailingStages?: AiTrailingStages | null;
}

/** One refused try of a cycle, as it stood before the model was asked again. */
export interface DecisionAttempt {
  rawResponse: string | null;
  decision: DecisionRecord['decision'];
  validationError: string | null;
  risk: DecisionRecord['risk'];
  outcome: DecisionRecord['outcome'];
  outcomeDetail: string | null;
}

export interface DecisionRecord {
  id: string;
  agentId: string;
  agentName: string;
  accountId: string;
  source: DataSource;
  venue: AccountVenue;
  ts: number;
  /** POSITION_CHANGE: a position on one of its pairs changed while the agent waited. */
  trigger: 'SCHEDULE' | 'RUN_ONCE' | 'ANALYZE' | 'POSITION_CHANGE';
  providerKind: ProviderKind | null;
  model: string;
  symbol: SymbolId;
  timeframe: Timeframe;
  snapshot: Quote | null;
  indicators: Record<string, number | null> | null;
  decision: AiDecisionData | null;
  rawResponse: string | null;
  validationError: string | null;
  risk: RiskResult | null;
  outcome: DecisionOutcome;
  outcomeDetail: string | null;
  /** Headlines the model saw, so a decision can be audited later. Null when news was off. */
  news: NewsItem[] | null;
  newsError: string | null;
  /** When a pending SIGNAL stops being actionable, on the feed's clock. */
  signalExpiresAt: number | null;
  orderId: string | null;
  fillIds: string[];
  /** What the user told the agent for this decision, when it was sent with a message. */
  ownerMessage?: string;
  /** What the model was shown of the agent's own past in this pair, when the owner turned it on. */
  pastTrades?: PastTrades;
  /**
   * Earlier tries of this cycle, oldest first. A reply the risk checks refused, or one that did
   * not parse, is shown to the model with the reasons and asked once more; the record's own
   * fields are the last try. Absent when the first reply was not refused.
   */
  attempts?: DecisionAttempt[];
  /** PROTECT only: the protection the decision saw, which an accepted suggestion must still match. */
  protectionBefore?: Protection;
  /** PROTECT only: the protection in force after the change was made. */
  protectionAfter?: Protection;
  latencyMs: number | null;
  inputTokens: number | null;
  outputTokens: number | null;
  estimatedCost: string | null;
  isMock: boolean;
}

/**
 * Whose result an arena row shows. ACCOUNT: a paper account's whole equity. AGENT: on an exchange
 * account, positions on the agent's pair that it traded since it was created (OKX history plus the open one). SHARED: another
 * agent on the same exchange account trades that pair, and one-way mode nets their positions.
 */
export type ArenaAttribution = 'ACCOUNT' | 'AGENT' | 'SHARED';

export interface ArenaRow {
  agentId: string;
  agentName: string;
  accountId: string;
  source: DataSource;
  venue: AccountVenue;
  /** The exchange whose prices and contracts produced the result, `okx` included. */
  marketExchange: string;
  isMock: boolean;
  providerName: string;
  model: string;
  symbol: SymbolId;
  /** Every pair the agent trades; `symbol` is the first. */
  symbols: SymbolId[];
  status: AgentStatus;
  initialBalance: string;
  /** The account's equity. On an exchange account it includes deposits and other agents' trading. */
  equity: string;
  attribution: ArenaAttribution;
  /** The agent's profit in USDT; null when another agent trades the same pair on its exchange account. */
  pnl: string | null;
  /** Null on exchange accounts, whose balance moves with deposits, and for a zero starting balance. */
  returnPct: number | null;
  realizedPnl: string | null;
  maxDrawdownPct: number | null;
  winRatePct: number | null;
  tradeCount: number;
  decisionCount: number;
  estimatedAiCost: string | null;
  /** A paper account's equity over time. Empty on exchange rows. */
  curve: { ts: number; equity: number }[];
  /** An exchange agent's own P&L over time, from 0 when it was made. Empty on paper and shared rows. */
  pnlCurve: { ts: number; pnl: number }[];
  /** Why an exchange row has no results, e.g. "Needs the OKX plugin". Absent when it has them. */
  historyUnavailable?: string;
}

export interface ExchangeStatus {
  accountId: string;
  name: string;
  venue: AccountVenue;
  /** Credentials are in memory for this process. False after every restart until reconnected or unlocked. */
  connected: boolean;
  /** Credentials are saved, sealed by the master password, and reconnect on unlock. */
  saved: boolean;
  /** Real orders allowed. Always true for OKX_DEMO once connected. */
  armed: boolean;
  /** Last sync with the exchange succeeded recently enough to trade on. */
  healthy: boolean;
  lastSyncAt: number | null;
  error: string | null;
  limits: RiskSettings;
  /** The exchange's plugin. `missing` means none is installed and approved, so nothing can connect or close. */
  plugin: ExchangePluginState;
  /** The connected key can transfer funds out of the account. Absent when it cannot. */
  canTransfer?: boolean;
  /** The exchange could not report the connected Demo key's permissions (Binance Demo). Absent when it could. */
  permissionsUnverified?: boolean;
  /** Positions with a fill whose exchange-held stop could not be placed yet (Binance). Absent when none. */
  unprotectedFills?: UnprotectedFill[];
  /** The connected session. Arming sends it back, so it applies only to the `limits` shown with it. Absent while disconnected. */
  sessionId?: string;
}

/** A fill left without its exchange-held stop: the pair, its position's side, why (redacted), and since when (ms). */
export interface UnprotectedFill {
  symbol: string;
  side: PositionSide;
  reason: string;
  since: number;
}

/** `GET /api/instruments/pending?exchange=<id>`: a pair listed but waiting for its leverage brackets, with the text an entry on it is refused with. */
export interface PendingInstrument extends InstrumentSpecification {
  notTradable: string;
}

/** A plugin's state in `ExchangeStatus`. `missing` appears only there, never in the plugin list. */
export interface ExchangePluginState {
  state: 'missing' | 'invalid' | 'stopped' | 'starting' | 'running' | 'crashed';
  problem?: string;
}

export type ExchangePluginRunState = Exclude<ExchangePluginState['state'], 'missing'>;

/** One installed exchange plugin. `publisherKey` is the whole key line: a key id is whatever its publisher chose. */
export interface InstalledExchangePlugin {
  id: string;
  name: string;
  version: string;
  official: boolean;
  keyId: string;
  publisherKey: string;
  state: ExchangePluginRunState;
  problem?: string;
  /** The official version the catalog offers in its place. `reinstall`: the installed one cannot run in this build, so it may be an older version. */
  update?: { version: string; reinstall?: boolean };
  /** What the connect dialog and the controls an exchange lacks are built from. Absent when the manifest cannot be read. */
  connect?: ExchangePluginConnect;
}

/** The parts of a plugin's manifest the web UI uses. */
export interface ExchangePluginConnect {
  environments: ('demo' | 'live')[];
  credentialFields: { name: string; label: string; secret: boolean }[];
  /** The exchange can hold a trailing stop (`native_protection.trailing`). */
  trailingStop: boolean;
  /** False when its trailing stop takes a ratio only, no price spread (Binance). Absent means it can. */
  trailingSpread?: boolean;
  /** The exchange holds several trailing stops on one position at once (OKX). Absent means it cannot. */
  trailingStages?: boolean;
  /** False when the exchange places an entry's stop only after the fill (Binance). Absent means the stop comes with the entry. */
  attachedProtection?: boolean;
}

/** An exchange the owner has accounts on but no plugin for. `problem` is why its install failed. */
export interface NeededExchangePlugin {
  id: string;
  name: string;
  problem?: string;
}

/** `GET /api/exchange-plugins`. */
export interface ExchangePluginList {
  installed: InstalledExchangePlugin[];
  needed: NeededExchangePlugin[];
  catalog: PluginCatalog;
}

/** What an official catalog offers this computer, or why it could not be read. */
export interface PluginCatalog {
  available: { id: string; name: string; version: string }[];
  error?: string;
}

/** A third-party upload waiting for the owner to type `TRUST <KEYID>`. */
export interface PendingExchangePlugin {
  token: string;
  id: string;
  name: string;
  version: string;
  keyId: string;
  publisherKey: string;
  /** The hosts the plugin says it talks to. */
  domains: string[];
}

/** The answer to an upload: installed at once (official key or already trusted), or waiting for approval. */
export type ExchangePluginUpload = { installed: InstalledExchangePlugin } | { pending: PendingExchangePlugin };

/** `POST /api/exchange-plugins/install`: installs from the official catalog, and retries a failed auto-install. */
export interface ExchangePluginInstallRequest {
  id: string;
}

/** `POST /api/exchange-plugins/approve`. `confirmation` must be exactly `TRUST <KEYID>`. */
export interface ExchangePluginApproveRequest {
  token: string;
  confirmation: string;
}

/** The phrase that approves a third-party plugin. */
export const pluginTrustPhrase = (keyId: string): string => `TRUST ${keyId}`;

/** Whom an integration may serve. `label` is the owner's own name; `ping` is whether a ping mentions them. */
export interface IntegrationAccess {
  users: { id: string; label: string; ping: boolean }[];
  chats: { id: string; label: string }[];
  /** Read commands anyone in an allowed chat may use, by MochiPrep's names (`chart` is the market alone). */
  open: string[];
}

/** One setting a plugin declares. Every value is a string: a whole number, `true` or `false`, or the `value` of an option. */
export interface IntegrationConfigField {
  name: string;
  label: string;
  secret: boolean;
  /** `text` when left out. */
  type?: 'text' | 'number' | 'toggle' | 'select';
  optional?: boolean;
  default?: string;
  help?: string;
  /** A heading above this field. */
  section?: string;
  options?: { value: string; label: string }[];
  min?: number;
  max?: number;
}

/** One installed integration plugin. A saved secret is never sent: `configured` names the fields with a saved value, and `values` holds those that are not secret. */
export interface InstalledIntegration {
  id: string;
  name: string;
  version: string;
  official: boolean;
  keyId: string;
  publisherKey: string;
  enabled: boolean;
  scopes: string[];
  domains: string[];
  configFields: IntegrationConfigField[];
  /** Language to the plugin's English text to its translation. */
  translations: Record<string, Record<string, string>>;
  configured: string[];
  values: Record<string, string>;
  access: IntegrationAccess;
  destinations: { id: string; name: string; private: boolean; deliveries: ('on' | 'ping')[] }[];
  state: 'disabled' | 'locked' | 'needs_config' | 'stopped' | 'starting' | 'running' | 'crashed' | 'invalid';
  problem?: string;
  connection?: { state: 'connected' | 'reconnecting' | 'refused'; reason?: string };
}

/** `GET /api/integrations`. */
export interface IntegrationList {
  installed: InstalledIntegration[];
  locked: boolean;
}

/** An upload waiting for the owner's approval. `newScopes` are those the installed version was not granted. */
export interface PendingIntegration {
  token: string;
  id: string;
  name: string;
  version: string;
  official: boolean;
  keyId: string;
  publisherKey: string;
  domains: string[];
  scopes: string[];
  newScopes: string[];
}

/** The answer to an upload, or to `POST /api/integrations/install`: an update asking for nothing new installs at once, anything else waits for approval. */
export type IntegrationUpload = { installed: InstalledIntegration } | { pending: PendingIntegration };

/** Typed by the user to arm real-money orders. */
export const ARM_PHRASE = 'TRADE REAL MONEY';

/** Starting ceilings for exchange accounts: deliberately far below the paper defaults. */
export const DEFAULT_LIVE_LIMITS: RiskSettings = {
  maxLeverage: 3,
  maxRiskPerTradePct: 0.5,
  maxDailyLossPct: 2,
  maxOpenPositions: 2,
  requireStopLoss: true,
  maxQuoteAgeSec: 10,
  maxNotional: 100,
};

export interface ReplayState {
  /** The replay's bars are in memory. Recorded OKX history loads the first time the replay is used. */
  loaded: boolean;
  playing: boolean;
  speed: number;
  now: number | null;
  startTime: number | null;
  endTime: number | null;
  atEnd: boolean;
  progress: number;
  /** 0..1 through downloading the replay's bars; absent unless downloading. */
  downloading?: number;
  /** Why the last load failed; absent unless it did. */
  loadError?: string;
  /** The pairs the loaded history covers, each on its exchange; absent on the synthetic tape and until loaded. */
  pairs?: ReplayPair[];
}

/** One pair of a replay: a symbol on an exchange (`okx`, `bybit`). The same symbol on two exchanges is two pairs. */
export interface ReplayPair {
  exchange: string;
  symbol: SymbolId;
}

/** Whole UTC days: `from` included, `to` excluded. */
export interface DateRange {
  from: number;
  to: number;
}

/** What loading a range of replay dates takes, worked out before anything is fetched. */
export interface ReplayPlan {
  range: DateRange;
  /** The dates plus the warm-up days before them: what is downloaded and held. */
  span: DateRange;
  /** How many of the pairs have anything to download. */
  pairs: number;
  /** The exchanges those pairs download from, OKX first. */
  exchanges: string[];
  /** Minutes still to download, summed over the pairs. */
  missingMinutes: number;
  requests: number;
  /** A guess from each exchange's measured pace at its rate limit. */
  seconds: number;
  downloadBytes: number;
  /** Saved bars in the span that are reused. */
  savedBytes: number;
}

export interface SavedReplayRange {
  start: number;
  end: number;
  /** The pairs with any bars in the stretch. */
  pairs: ReplayPair[];
  /** Each of `pairs` is saved over the whole stretch. */
  complete: boolean;
  bytes: number;
  /** The loaded replay plays part of it, so it cannot be deleted now. */
  inUse: boolean;
}

export interface ReplayDataView {
  /** False while the replay plays the synthetic tape (offline). */
  history: boolean;
  loaded: DateRange | null;
  chosen: DateRange | null;
  /** The pairs chosen last, or the built-in ones until then. */
  pairs: ReplayPair[];
  /** Those of `pairs` that replay accounts use, which cannot be left out. */
  requiredPairs: ReplayPair[];
  maxPairs: number;
  /** Every minute of `chosen` is saved, so it loads with no download. */
  chosenReady: boolean;
  saved: SavedReplayRange[];
  /** The latest `to` that can be picked: the last UTC midnight. */
  latest: number;
  maxDays: number;
  warmupDays: number;
  bytesPerBar: number;
}

export type ServerEvent =
  | { type: 'heartbeat' }
  /** `exchange` is set only for another exchange than OKX (`bybit`), live or replayed; OKX's quotes leave it out. */
  | { type: 'quote'; quote: Quote; exchange?: string }
  | { type: 'feed'; status: FeedStatus }
  | { type: 'replay'; state: ReplayState }
  | { type: 'invalidate'; topics: Topic[] }
  | { type: 'toast'; level: 'info' | 'warn' | 'error'; message: string };

export type Topic = 'accounts' | 'orders' | 'positions' | 'agents' | 'decisions' | 'providers' | 'arena' | 'exchange' | 'instruments' | 'news' | 'vault' | 'templates' | 'integrations';

/** OFF: no master password, AI keys are stored unencrypted. LOCKED: secrets are sealed and not yet loaded. */
/** `GET /api/health`. `version` is the running backend's own, so a Dev build names its Dev version. */
export interface HealthStatus {
  ok: boolean;
  version: string;
}

export type VaultStatus = 'OFF' | 'LOCKED' | 'UNLOCKED';

/** Typed to delete a vault whose password is lost. */
export const VAULT_RESET_PHRASE = 'DELETE SAVED KEYS';
