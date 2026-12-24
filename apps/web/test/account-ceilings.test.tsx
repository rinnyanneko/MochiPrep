import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_ACCOUNT_CONFIG, DEFAULT_LIVE_LIMITS, DEFAULT_RISK_SETTINGS, type Agent, type ExchangeStatus, type RiskSettings } from '@mochiprep/shared';
import { ArmLimits, ConnectForm } from '../src/components/ExchangeCard';
import { tighterCeilings } from '../src/lib/ceilings';
import { AgentForm } from '../src/pages/Agents';
import { useApp, type AccountView } from '../src/store';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const noop = () => undefined;
const okx = { id: 'okx', name: 'OKX' };
/** What the owner set on the agent, against the ceilings a new exchange account starts with. */
const agentRisk: RiskSettings = { ...DEFAULT_RISK_SETTINGS, maxLeverage: 3, maxRiskPerTradePct: 2, maxDailyLossPct: 1, maxOpenPositions: 3, maxQuoteAgeSec: 10, maxNotional: 50_000 };

/** The rendered field with this label: its input and any note under it. */
const field = (html: string, label: string) => {
  const found = html.split('<label').find((part) => part.includes(`>${label}</span>`));
  expect(found, `no field "${label}"`).toBeDefined();
  return found!;
};

describe('tighterCeilings', () => {
  it('names each limit where the account is stricter than the agent, with the value that applies', () => {
    expect(tighterCeilings(agentRisk, DEFAULT_LIVE_LIMITS)).toEqual({ maxRiskPerTradePct: 0.5, maxOpenPositions: 2, maxNotional: 100 });
  });

  it('names nothing where the account has no ceilings', () => {
    expect(tighterCeilings(agentRisk, null)).toEqual({});
    expect(tighterCeilings(agentRisk, undefined)).toEqual({});
  });
});

describe('Account ceilings in the connect form', () => {
  const connect = (preset: ExchangeStatus | null) => renderToStaticMarkup(<ConnectForm target={okx} preset={preset} onClose={noop} />);

  it('offers the risk per trade, at the starting ceiling for a new account', () => {
    expect(field(connect(null), 'Risk per trade (%)')).toContain('value="0.5"');
  });

  it("shows a reconnected account's own risk per trade", () => {
    const preset: ExchangeStatus = {
      accountId: 'a1', name: 'Main', venue: 'OKX_LIVE', connected: false, saved: false, armed: false, healthy: false, lastSyncAt: null, error: null,
      limits: { ...DEFAULT_LIVE_LIMITS, maxRiskPerTradePct: 1.25 }, plugin: { state: 'running' },
    };
    expect(field(connect(preset), 'Risk per trade (%)')).toContain('value="1.25"');
  });

  it('says it sizes agents only, since an order you place yourself keeps the size you typed', () => {
    expect(field(connect(null), 'Risk per trade (%)')).toContain('Agents only');
  });
});

describe('Arming', () => {
  it('restates the risk per trade with the other ceilings', () => {
    const html = renderToStaticMarkup(<ArmLimits limits={{ ...DEFAULT_LIVE_LIMITS, maxRiskPerTradePct: 1.25 }} />);
    expect(html).toContain('1.25%');
    expect(html).toContain('Up to 100 USDT per order, 3x leverage');
    expect(html).toContain('Up to 2 positions, new orders stop after a 2% daily loss');
  });
});

describe('Agent form on an account with ceilings', () => {
  const before = { accounts: useApp.getInitialState().accounts, source: useApp.getInitialState().source };
  // A server render reads the store's initial state, not what setState changed after it.
  afterEach(() => void Object.assign(useApp.getInitialState(), before));

  const form = (venue: AccountView['venue'], liveLimits: RiskSettings | null, risk: RiskSettings = agentRisk) => {
    const amounts = { initialBalance: '0', walletBalance: '0', usedMargin: '0', realizedPnl: '0', feesPaid: '0', fundingPaid: '0' };
    const account: AccountView = {
      id: 'a1', name: 'Main', source: 'LIVE', venue, exchangeUid: null, liveLimits, isDemo: false, ...amounts, config: DEFAULT_ACCOUNT_CONFIG, createdAt: 0,
      balance: { accountId: 'a1', ...amounts, availableBalance: '0', orderMargin: '0', equity: '0', unrealizedPnl: '0' },
    };
    Object.assign(useApp.getInitialState(), { source: 'LIVE', accounts: [account] });
    const agent = {
      id: 'g1', name: 'Kinako', providerId: 'p', model: 'm', symbols: ['BTCUSDT'], timeframe: '15m', strategy: '', accountId: 'a1',
      risk, intervalSec: 900, executionMode: 'SIGNAL', useNews: false, allowTrailingStop: false, learnFromTrades: false, running: false,
    } as unknown as Agent;
    return renderToStaticMarkup(<AgentForm agent={agent} onClose={noop} />).replaceAll('&#x27;', "'");
  };
  const CEILING = "The account's ceiling applies: ";
  const FLOOR = "The account's minimum applies: ";
  const STOP = 'The account always requires a stop loss.';

  it('marks each limit the account holds lower, with the value that applies, and leaves what was typed', () => {
    const html = form('OKX_LIVE', DEFAULT_LIVE_LIMITS);
    expect(field(html, 'Risk per trade (%)')).toContain('value="2"');
    expect(field(html, 'Risk per trade (%)')).toContain(`>${CEILING}0.5<`);
    expect(field(html, 'Max open positions')).toContain(`>${CEILING}2<`);
    expect(field(html, 'Max notional (USDT)')).toContain(`>${CEILING}100<`);
  });

  it('marks nothing where the agent is as strict as the account, or stricter', () => {
    const html = form('OKX_LIVE', DEFAULT_LIVE_LIMITS);
    expect(field(html, 'Max leverage (x)')).not.toContain(CEILING);
    expect(field(html, 'Max daily loss (%)')).not.toContain(CEILING);
    expect(field(html, 'Max quote age (s)')).not.toContain(CEILING);
  });

  it('marks nothing on a paper account, which has no ceilings', () => {
    const html = form('PAPER', null, { ...agentRisk, requireStopLoss: false });
    for (const note of [CEILING, FLOOR, STOP]) expect(html).not.toContain(note);
  });

  it('says the account requires a stop loss when the agent does not', () => {
    expect(form('OKX_LIVE', DEFAULT_LIVE_LIMITS, { ...agentRisk, requireStopLoss: false })).toContain(STOP);
    expect(form('OKX_LIVE', DEFAULT_LIVE_LIMITS)).not.toContain(STOP);
    expect(form('OKX_LIVE', { ...DEFAULT_LIVE_LIMITS, requireStopLoss: false }, { ...agentRisk, requireStopLoss: false })).not.toContain(STOP);
  });

  it("marks the account's minimum confidence where it is the higher one, as a percentage", () => {
    const limits = { ...DEFAULT_LIVE_LIMITS, minConfidence: 0.9 };
    const confidence = (risk: RiskSettings) => field(form('OKX_LIVE', limits, risk), 'Min confidence (%)');
    expect(confidence({ ...agentRisk, minConfidence: 0.5 })).toContain(`>${FLOOR}90%<`);
    // An agent saved without a minimum has none.
    expect(confidence(agentRisk)).toContain(`>${FLOOR}90%<`);
    expect(confidence({ ...agentRisk, minConfidence: 0.9 })).not.toContain(FLOOR);
    expect(field(form('OKX_LIVE', DEFAULT_LIVE_LIMITS, { ...agentRisk, minConfidence: 0.5 }), 'Min confidence (%)')).not.toContain(FLOOR);
  });
});
