import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ARM_PHRASE, DEFAULT_ACCOUNT_CONFIG, DEFAULT_LIVE_LIMITS, DEFAULT_RISK_SETTINGS, type Agent, type ExchangeStatus, type PaperAccount, type RiskSettings } from '@mochiprep/shared';
import { CeilingsForm, editFor, putCeilings, type CeilingEdit } from '../src/components/CeilingsDialog';
import { ArmLimits, ConnectForm, StatusRow } from '../src/components/ExchangeCard';
import { api } from '../src/lib/api';
import { raisesCeiling, tighterCeilings } from '../src/lib/ceilings';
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

  it("starts over from the account's ceilings when they changed since it was opened", () => {
    const preset = { accountId: 'a1', name: 'Main', venue: 'OKX_LIVE', limits: DEFAULT_LIVE_LIMITS } as ExchangeStatus;
    const initial = useApp.getInitialState();
    const before = initial.exchange;
    const CHANGED = 'data-testid="ceilings-changed"';
    try {
      Object.assign(initial, { exchange: [{ ...preset, limits: { ...DEFAULT_LIVE_LIMITS } }] });
      expect(connect(preset)).not.toContain(CHANGED);
      Object.assign(initial, { exchange: [{ ...preset, limits: { ...DEFAULT_LIVE_LIMITS, maxNotional: 20 } }] });
      const html = connect(preset);
      expect(field(html, 'Max per order (USDT)')).toContain('value="20"');
      expect(html).toContain(CHANGED);
    } finally {
      Object.assign(initial, { exchange: before });
    }
  });

  it('says it sizes agents only, since an order you place yourself keeps the size you typed', () => {
    expect(field(connect(null), 'Risk per trade (%)')).toContain('Agents only');
  });
});

describe('Changing the ceilings of an account', () => {
  const put = vi.spyOn(api, 'put');
  const get = vi.spyOn(api, 'get');
  afterEach(() => {
    put.mockReset();
    get.mockReset();
    useApp.setState({ exchange: [] });
  });
  const armed: ExchangeStatus = {
    accountId: 'a1', name: 'Main', venue: 'OKX_LIVE', connected: true, saved: false, armed: true, healthy: true, lastSyncAt: null, error: null,
    limits: DEFAULT_LIVE_LIMITS, plugin: { state: 'running' }, sessionId: 's1',
  };
  const edit = (patch: Partial<RiskSettings>, phrase = ''): CeilingEdit => ({ shown: DEFAULT_LIVE_LIMITS, limits: { ...DEFAULT_LIVE_LIMITS, ...patch }, phrase });
  const form = (status: ExchangeStatus, typed: CeilingEdit) => renderToStaticMarkup(<CeilingsForm status={status} edit={typed} busy={false} onEdit={noop} onSave={noop} onClose={noop} />);
  const PHRASE = 'data-testid="ceilings-phrase"';
  const saveIsOff = (html: string) => /<button[^>]*\sdisabled=""[^>]*>Save<\/button>/.test(html);

  it('offers every ceiling the agent form can name, at what the account has', () => {
    const html = form(armed, edit({}));
    const shown = { 'Max per order (USDT)': 100, 'Max leverage (x)': 3, 'Max daily loss (%)': 2, 'Max positions': 2, 'Risk per trade (%)': 0.5, 'Max quote age (s)': 10 };
    for (const [label, value] of Object.entries(shown)) expect(field(html, label)).toContain(`value="${value}"`);
    // Nothing changed yet.
    expect(saveIsOff(html)).toBe(true);
  });

  it('takes the phrase to raise a ceiling of an armed real account', () => {
    const html = form(armed, edit({ maxNotional: 500 }));
    expect(html).toContain(PHRASE);
    expect(saveIsOff(html)).toBe(true);
    expect(saveIsOff(form(armed, edit({ maxNotional: 500 }, ARM_PHRASE)))).toBe(false);
  });

  it('takes no edit while a save is out, since closing after it would drop them', () => {
    const raised = edit({ maxNotional: 500 }, ARM_PHRASE);
    const inputs = (busy: boolean) => renderToStaticMarkup(<CeilingsForm status={armed} edit={raised} busy={busy} onEdit={noop} onSave={noop} onClose={noop} />).match(/<input[^>]*>/g)!;
    expect(inputs(false)).toHaveLength(7);
    expect(inputs(false).filter((input) => input.includes('disabled=""'))).toEqual([]);
    expect(inputs(true).filter((input) => !input.includes('disabled=""'))).toEqual([]);
  });

  it('takes no phrase to lower one, or while disarmed, or on demo funds', () => {
    for (const html of [
      form(armed, edit({ maxNotional: 50 })),
      form({ ...armed, armed: false }, edit({ maxNotional: 500 })),
      form({ ...armed, venue: 'OKX_DEMO' }, edit({ maxNotional: 500 })),
    ]) {
      expect(html).not.toContain(PHRASE);
      expect(saveIsOff(html)).toBe(false);
    }
  });

  it('knows a raise in any of them, whatever the others do', () => {
    for (const key of ['maxLeverage', 'maxRiskPerTradePct', 'maxDailyLossPct', 'maxOpenPositions', 'maxQuoteAgeSec', 'maxNotional'] as const) {
      const from = DEFAULT_LIVE_LIMITS;
      const lower = Object.fromEntries(Object.entries(from).map(([k, v]) => [k, typeof v === 'number' ? v / 2 : v])) as unknown as RiskSettings;
      expect(raisesCeiling(from, lower)).toBe(false);
      expect(raisesCeiling(from, { ...lower, [key]: from[key] * 2 })).toBe(true);
    }
    expect(raisesCeiling(DEFAULT_LIVE_LIMITS, DEFAULT_LIVE_LIMITS)).toBe(false);
  });

  it('starts over from the ceilings the account has once they are not those it began from', () => {
    const typed = edit({ maxNotional: 500 }, ARM_PHRASE);
    // Every sync reads the status anew: equal ceilings are the same ones.
    expect(editFor(typed, { ...DEFAULT_LIVE_LIMITS })).toBe(typed);
    const now = { ...DEFAULT_LIVE_LIMITS, maxLeverage: 1 };
    expect(editFor(typed, now)).toEqual({ shown: now, limits: now, phrase: '' });
  });

  it('sends what was shown with the change, and the phrase only when it was asked for', async () => {
    put.mockResolvedValue({});
    const sent = () => JSON.parse(JSON.stringify(put.mock.lastCall)) as unknown;
    const raised = edit({ maxNotional: 500 }, ARM_PHRASE);
    await putCeilings(armed, raised);
    expect(sent()).toEqual(['/accounts/a1/limits', { limits: raised.limits, shown: DEFAULT_LIVE_LIMITS, confirmation: ARM_PHRASE }]);
    const lowered = edit({ maxNotional: 50 });
    await putCeilings(armed, lowered);
    expect(sent()).toEqual(['/accounts/a1/limits', { limits: lowered.limits, shown: DEFAULT_LIVE_LIMITS }]);
    expect(get).not.toHaveBeenCalled();
  });

  it('reads the account again when the server refuses, and still reports the refusal', async () => {
    const now = { ...armed, limits: { ...DEFAULT_LIVE_LIMITS, maxNotional: 20 } };
    put.mockRejectedValue(new Error('were changed'));
    get.mockResolvedValue([now]);
    await expect(putCeilings(armed, edit({ maxNotional: 50 }))).rejects.toThrow('were changed');
    expect(get).toHaveBeenCalledWith('/exchange/status');
    expect(useApp.getState().exchange).toEqual([now]);
  });

  it('is on every account row, connected or not', () => {
    const row = (status: ExchangeStatus, account?: PaperAccount) => renderToStaticMarkup(<StatusRow status={status} account={account} onReconnect={noop} onArm={noop} />);
    const account = { id: 'a1', name: 'Main', venue: 'OKX_LIVE' } as PaperAccount;
    const off = /<button[^>]*\sdisabled=""[^>]*>(?:(?!<\/button>).)*Ceilings<\/button>/s;
    for (const status of [armed, { ...armed, connected: false, armed: false }]) {
      const html = row(status, account);
      expect(html).toMatch(/Ceilings<\/button>/);
      expect(html).not.toMatch(off);
    }
    // Loading the account moves its row to another group, which would drop an open dialog.
    expect(row(armed)).toMatch(off);
  });
});

describe('Arming', () => {
  it('restates the risk per trade with the other ceilings', () => {
    const html = renderToStaticMarkup(<ArmLimits limits={{ ...DEFAULT_LIVE_LIMITS, maxRiskPerTradePct: 1.25 }} />);
    expect(html).toContain('1.25%');
    expect(html).toContain('Up to 100 USDT per order, 3x leverage');
    expect(html).toContain('Up to 2 positions, new orders stop after a 2% daily loss');
    expect(html).toContain('No new positions on prices older than 10 seconds');
  });
});

describe('Agent form on an account with ceilings', () => {
  const { accounts, source, exchange } = useApp.getInitialState();
  const before = { accounts, source, exchange };
  // A server render reads the store's initial state, not what setState changed after it.
  afterEach(() => void Object.assign(useApp.getInitialState(), before));

  const form = (venue: AccountView['venue'], liveLimits: RiskSettings | null, risk: RiskSettings = agentRisk) => {
    const amounts = { initialBalance: '0', walletBalance: '0', usedMargin: '0', realizedPnl: '0', feesPaid: '0', fundingPaid: '0' };
    const account: AccountView = {
      id: 'a1', name: 'Main', source: 'LIVE', venue, exchangeUid: null, liveLimits, isDemo: false, ...amounts, config: DEFAULT_ACCOUNT_CONFIG, createdAt: 0,
      balance: { accountId: 'a1', ...amounts, availableBalance: '0', orderMargin: '0', equity: '0', unrealizedPnl: '0' },
    };
    const status = { accountId: 'a1', name: 'Main', venue, limits: liveLimits } as ExchangeStatus;
    Object.assign(useApp.getInitialState(), { source: 'LIVE', accounts: [account], exchange: venue === 'PAPER' ? [] : [status] });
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

  it("offers to change the account's ceilings there, on an exchange account only", () => {
    const CHANGE = "Change the account's ceilings";
    expect(form('OKX_LIVE', DEFAULT_LIVE_LIMITS)).toContain(CHANGE);
    expect(form('PAPER', null)).not.toContain(CHANGE);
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
