import type { ReactNode } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_ACCOUNT_CONFIG, DEFAULT_RISK_SETTINGS, type Agent, type ArenaRow, type AutoPairs, type DecisionRecord, type PairScan } from '@mochiprep/shared';
import { ScanDetail, ScanRow } from '../src/components/PairScans';
import { agentEntries, autoSettings, NEW_AUTO, noAuto, pairsLabel, pairSymbol } from '../src/lib/auto-pairs';
import { AgentCard, AgentForm } from '../src/pages/Agents';
import { ArenaPage } from '../src/pages/Arena';
import { useApp, type AccountView, type PairList } from '../src/store';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});
// A dialog renders into a portal, which a server render leaves out.
vi.mock('../src/components/ui', async (original) => ({
  ...(await original<typeof import('../src/components/ui')>()),
  Dialog: ({ open, children }: { open: boolean; children: ReactNode }) => (open ? children : null),
}));

const noop = () => undefined;
// A server render reads the store's initial state, not what setState changed after it.
const seed = (patch: Partial<ReturnType<typeof useApp.getState>>) => Object.assign(useApp.getInitialState(), patch);
const before = { ...useApp.getInitialState() };
afterEach(() => void seed(before));

const account = (venue: AccountView['venue'], source: AccountView['source'] = 'LIVE'): AccountView => {
  const amounts = { initialBalance: '0', walletBalance: '0', usedMargin: '0', realizedPnl: '0', feesPaid: '0', fundingPaid: '0' };
  return {
    id: 'a1', name: 'Main', source, venue, exchangeUid: null, liveLimits: null, isDemo: false, ...amounts, config: DEFAULT_ACCOUNT_CONFIG, createdAt: 0,
    balance: { accountId: 'a1', ...amounts, availableBalance: '0', orderMargin: '0', equity: '0', unrealizedPnl: '0' },
  };
};
const AUTO_PAIRS: AutoPairs = { maxPairs: 3, scanHours: 12, exclude: ['DOGEUSDT'], nextScanAt: 5, failures: 1, leaving: ['SUIUSDT'], problem: null };
const agent = (patch: Partial<Agent> = {}): Agent =>
  ({
    id: 'g1', name: 'Kinako', providerId: 'p', model: 'm', symbol: 'BTCUSDT', symbols: ['BTCUSDT'], timeframe: '15m', strategy: '', accountId: 'a1',
    risk: DEFAULT_RISK_SETTINGS, intervalSec: 900, executionMode: 'SIGNAL', useNews: false, allowTrailingStop: false, learnFromTrades: false,
    status: 'IDLE', running: false, nextRunAt: null, lastRunAt: null, statusDetail: null, consecutiveErrors: 0, isDemo: false, createdAt: 0, ...patch,
  });
const text = (html: string) => html.replaceAll('&#x27;', "'").replaceAll('&gt;', '>');

describe('where AUTO works', () => {
  const list = (exchange: string, patch: Partial<PairList> = {}): PairList => ({ exchange, name: exchange, symbols: [], ...patch });
  const paper = { venue: 'PAPER' } as const;
  const bybit = { venue: 'PAPER', marketExchange: 'bybit' } as const;

  it('is a live paper account on an exchange that can list its market', () => {
    expect(noAuto(paper, 'LIVE', [list('okx')])).toBeNull();
    expect(noAuto(bybit, 'LIVE', [list('okx', { noAutoPairs: 'OLD_PLUGIN' }), list('bybit')])).toBeNull();
    // Not known yet: the core checks when it is saved.
    expect(noAuto(paper, 'LIVE', null)).toBeNull();
  });

  it('is no Demo or real account, and no replay, whatever has loaded', () => {
    for (const venue of ['OKX_DEMO', 'BYBIT_LIVE'] as const) {
      expect(noAuto({ venue }, 'LIVE', null)).toEqual({ text: 'AUTO works only on live paper accounts for now.', fixable: false });
    }
    expect(noAuto(paper, 'REPLAY', null)).toEqual({ text: 'AUTO does not work in the replay, which holds only the pairs you chose.', fixable: false });
  });

  it('says what is missing, and whether the owner can fix it', () => {
    const why = (row: PairList) => noAuto(bybit, 'LIVE', [list('okx'), row]);
    expect(why(list('bybit', { noAutoPairs: 'OFFLINE' }))).toEqual({ text: 'AUTO needs live market data, which is turned off.', fixable: false });
    expect(why(list('bybit', { noAutoPairs: 'OLD_PLUGIN' }))).toEqual({ text: 'Update the Bybit plugin in Settings > Exchanges to use AUTO.', fixable: true });
    const missing = { text: 'Needs the Bybit plugin. Install it in Settings > Exchanges.', fixable: true };
    expect(why(list('bybit', { noAutoPairs: 'PLUGIN' }))).toEqual(missing);
    // An exchange without its plugin has no list.
    expect(noAuto(bybit, 'LIVE', [list('okx')])).toEqual(missing);
  });
});

describe("AUTO's settings", () => {
  it('start at five pairs every four hours, and otherwise are the agent\'s own three', () => {
    expect(NEW_AUTO).toEqual({ maxPairs: 5, scanHours: 4, exclude: [] });
    expect(autoSettings(null)).toEqual(NEW_AUTO);
    expect(autoSettings(agent())).toEqual(NEW_AUTO);
    // The core refuses the state of the scans among them.
    expect(autoSettings(agent({ autoPairs: AUTO_PAIRS }))).toEqual({ maxPairs: 3, scanHours: 12, exclude: ['DOGEUSDT'] });
  });

  it.each(['doge', ' DOGE ', 'DOGEUSDT', 'doge-usdt', 'DOGE-USDT-SWAP'])('reads %s as DOGEUSDT', (typed) => {
    expect(pairSymbol(typed)).toBe('DOGEUSDT');
  });
});

describe('AUTO in the agent form', () => {
  const form = (of: Agent, on: AccountView, source: 'LIVE' | 'REPLAY' = 'LIVE') => {
    seed({ source, accounts: [on], symbols: ['BTCUSDT', 'ETHUSDT'] });
    return text(renderToStaticMarkup(<AgentForm agent={of} onClose={noop} />));
  };
  const button = (html: string, name: string) => [...html.matchAll(/<button[^>]*>.*?<\/button>/g)].map((m) => m[0]).find((b) => b.replace(/<[^>]*>/g, '') === name);

  it('is an unpressed button before the pairs', () => {
    const html = form(agent(), account('PAPER'));
    expect(button(html, 'AUTO')).toContain('aria-pressed="false"');
    expect(button(html, 'AUTO')).not.toContain('disabled=""');
    expect(html.indexOf('>AUTO<')).toBeLessThan(html.indexOf('>BTC<'));
    expect(html).toContain('Pairs (1 of up to 10)');
    expect(html).not.toContain('Look again every');
  });

  it('shows its settings instead of the pairs when it is on', () => {
    const html = form(agent({ autoPairs: AUTO_PAIRS, symbols: ['ETHUSDT'] }), account('PAPER'));
    expect(button(html, 'AUTO')).toContain('aria-pressed="true"');
    expect(html).toContain('Pairs (chosen by the agent)');
    expect(button(html, 'BTC')).toBeUndefined();
    expect(button(html, 'ETH')).toBeUndefined();
    expect(html).toContain('<option value="3" selected="">3 pairs</option>');
    expect(html).toContain('<option value="1">1 pair</option>');
    expect(html).toContain('<option value="12" selected="">12 hours</option>');
    expect(html).toContain('Remove DOGEUSDT');
    expect(html).toContain('Each look is one more AI call. If nothing suits, the agent opens nothing.');
    expect(html).not.toContain('One AI call decides every picked pair');
    expect(html).not.toContain('Add more pairs in Settings.');
  });

  it('is disabled where it cannot work, with the reason in its tooltip only', () => {
    const demo = form(agent(), account('OKX_DEMO'));
    const why = 'AUTO works only on live paper accounts for now.';
    expect(button(demo, 'AUTO')).toContain('disabled=""');
    expect(button(demo, 'AUTO')).toContain(`title="${why}"`);
    expect(demo.split(why)).toHaveLength(2);
    expect(button(form(agent(), account('PAPER', 'REPLAY'), 'REPLAY'), 'AUTO')).toContain('title="AUTO does not work in the replay');
  });
});

describe('an agent on AUTO where its pairs were', () => {
  const card = (of: Agent) => {
    seed({ source: 'LIVE', accounts: [account('PAPER')] });
    return text(renderToStaticMarkup(<AgentCard agent={of} selected={false} onSelect={noop} onEdit={noop} />));
  };
  const badges = (html: string) => html.match(/data-testid="agent-(status|mode|news)"/g);
  const two = { symbols: ['SUIUSDT', 'AVAXUSDT'] };
  const onAuto = (patch: Partial<Agent> = {}, state: Partial<AutoPairs> = {}) => agent({ ...two, ...patch, autoPairs: { ...AUTO_PAIRS, ...state } });

  it('says AUTO, with the pairs in the tooltip', () => {
    expect(pairsLabel(onAuto())).toEqual({ text: 'AUTO', title: 'SUIUSDT, AVAXUSDT' });
    expect(pairsLabel(onAuto({ symbols: [] }))).toEqual({ text: 'AUTO', title: 'No pairs now' });
    expect(pairsLabel(agent(two))).toEqual({ text: 'SUIUSDT, AVAXUSDT', title: 'SUIUSDT, AVAXUSDT' });
  });

  it('shows only that on its card, with no badge of its own', () => {
    const html = card(onAuto());
    expect(html).toContain('title="SUIUSDT, AVAXUSDT">AUTO · 15m · every 15m<');
    expect(html.split('SUIUSDT')).toHaveLength(2);
    expect(badges(html)).toEqual(badges(card(agent(two))));
    expect(card(agent(two))).toContain('>SUIUSDT, AVAXUSDT · 15m · every 15m<');
  });

  it('says on its card why it could not choose, once', () => {
    const problem = 'Could not read the market: timed out';
    expect(card(onAuto())).not.toContain('Could not choose pairs');
    expect(card(onAuto({}, { problem }))).toContain(`Could not choose pairs: ${problem}`);
    // An error that pauses the agent is its status too.
    const paused = card(onAuto({ statusDetail: problem }, { problem }));
    expect(paused.split(problem)).toHaveLength(2);
    expect(paused).not.toContain('Could not choose pairs');
  });

  it('reads the same in the Arena', () => {
    const row = {
      agentId: 'g1', agentName: 'Kinako', accountId: 'a1', source: 'LIVE', venue: 'PAPER', marketExchange: 'okx', isMock: false, providerName: 'P', model: 'm',
      symbol: 'SUIUSDT', ...two, status: 'IDLE', initialBalance: '10000', equity: '10000', attribution: 'SHARED', pnl: null, returnPct: null, realizedPnl: null,
      maxDrawdownPct: null, winRatePct: null, tradeCount: 0, decisionCount: 0, estimatedAiCost: null, curve: [], pnlCurve: [],
    } satisfies ArenaRow;
    seed({ source: 'LIVE', arena: [row], agents: [onAuto()] });
    expect(renderToStaticMarkup(<ArenaPage />)).toContain('title="SUIUSDT, AVAXUSDT">AUTO<');
    seed({ agents: [agent(two)] });
    expect(renderToStaticMarkup(<ArenaPage />)).toContain('title="SUIUSDT, AVAXUSDT">SUIUSDT, AVAXUSDT<');
  });
});

describe('a scan among the decisions', () => {
  const scan = (patch: Partial<PairScan> = {}): PairScan => ({
    id: 'scan_1', agentId: 'g1', ts: 1_000, trigger: 'SCHEDULE', outcome: 'PICKED', detail: null, market: 288, passed: 33, looked: 24, maxPairs: 3,
    changes: [
      { symbol: 'SUIUSDT', change: 'ADDED', reason: '1h breakout' },
      { symbol: 'AVAXUSDT', change: 'KEPT', reason: 'trend intact' },
      { symbol: 'SOLUSDT', change: 'LEAVING', reason: 'Not picked' },
      { symbol: 'DOGEUSDT', change: 'DROPPED', reason: 'Not picked' },
      { symbol: 'XRPUSDT', change: 'SKIPPED', reason: 'Other already trades it' },
    ],
    nextScanAt: 2_000, providerKind: 'OPENAI', model: 'm', rawResponse: '{}', latencyMs: 40, inputTokens: 10, outputTokens: 5, estimatedCost: '0.01', ...patch,
  });
  const decision = (id: string, ts: number) => ({ id, ts }) as DecisionRecord;
  const ids = (decisions: DecisionRecord[], scans: PairScan[], limit: number) => agentEntries(decisions, scans, limit).map((e) => ('scan' in e ? e.scan.id : e.decision.id));
  const detail = (of: PairScan, by: Agent = agent({ autoPairs: AUTO_PAIRS })) => text(renderToStaticMarkup(<ScanDetail scan={of} agent={by} onScanned={noop} />));
  const plain = (html: string) => html.replace(/<[^>]*>/g, ' ').replace(/ +/g, ' ');

  it('stands in time order, before the cycle that followed it', () => {
    const scans = [scan({ id: 's3', ts: 30 }), scan({ id: 's1', ts: 10 })];
    expect(ids([decision('d3b', 30), decision('d3a', 30), decision('d2', 20)], scans, 60)).toEqual(['d3b', 'd3a', 's3', 'd2', 's1']);
    expect(ids([], scans, 60)).toEqual(['s3', 's1']);
  });

  it('is left out where older decisions are too', () => {
    const scans = [scan({ id: 's2', ts: 20 }), scan({ id: 's1', ts: 10 })];
    const decisions = [decision('d3', 30), decision('d2', 20)];
    expect(ids(decisions, scans, 2)).toEqual(['d3', 'd2', 's2']);
    expect(ids(decisions, scans, 3)).toEqual(['d3', 'd2', 's2', 's1']);
    // The newest one stays: it says why the agent has these pairs, and holds Scan now.
    expect(ids([decision('d9', 90), decision('d8', 80)], scans, 2)).toEqual(['d9', 'd8', 's2']);
  });

  it('says what was picked, kept and dropped, and why', () => {
    const html = plain(detail(scan()));
    expect(html).toContain('Pairs chosen');
    expect(html).toContain('288 pairs → 24 looked at → 2 picked');
    expect(html).toContain('+ Added SUIUSDT 1h breakout');
    expect(html).toContain('= Kept AVAXUSDT trend intact');
    expect(html).toContain('→ Leaving SOLUSDT Not picked. Leaves once nothing is open on it.');
    expect(html).toContain('- Dropped DOGEUSDT Not picked');
    expect(html).toContain('× Not used XRPUSDT Other already trades it');
    expect(html).toContain("The reasons are the model's own and unverified. DYOR.");
    expect(html).toContain('10 / 5');
    expect(html).toContain('$0.01');
  });

  it.each([
    ['NO_PAIRS', 'No suitable pairs', '288 pairs → 24 looked at → 0 picked'],
    ['NO_SLOTS', 'No free slot', ''],
    ['FAILED', 'Scan failed', 'Could not read the market: timed out'],
    ['STOPPED', 'Scan stopped', '10 / 5'],
  ] as const)('says how one that ended %s ended', (outcome, badge, says) => {
    const read = outcome === 'NO_SLOTS' ? { market: 0, looked: 0 } : {};
    const html = plain(detail(scan({ outcome, changes: [], detail: outcome === 'FAILED' ? says : null, ...read })));
    expect(html).toContain(badge);
    expect(html).toContain(says);
    expect(html.includes('looked at')).toBe(outcome === 'NO_PAIRS');
    // No reasons, nothing to say about them.
    expect(html).not.toContain('unverified');
  });

  it('is due with the next cycle while its time has passed, as after a first failure', () => {
    const next = (nextScanAt: number | null) => plain(detail(scan({ outcome: 'FAILED', ts: 1_000, nextScanAt })));
    expect(next(null)).toContain('Next scan With the next cycle');
    expect(next(900)).toContain('Next scan With the next cycle');
    expect(next(2_000)).not.toContain('With the next cycle');
  });

  it('claims no unknown cost where no model was asked', () => {
    const asked = { rawResponse: null, latencyMs: null, inputTokens: null, outputTokens: null, estimatedCost: null };
    expect(plain(detail(scan(asked)))).not.toContain('Unknown');
    expect(plain(detail(scan({ estimatedCost: null })))).toContain('Unknown (set prices in Settings)');
  });

  it('shows a reason as text, never as markup', () => {
    const html = renderToStaticMarkup(<ScanDetail scan={scan({ changes: [{ symbol: 'SUIUSDT', change: 'ADDED', reason: '<b>buy</b>' }] })} agent={agent()} onScanned={noop} />);
    expect(html).toContain('&lt;b&gt;buy&lt;/b&gt;');
  });

  it('offers a new scan only while the agent is on AUTO', () => {
    expect(detail(scan())).toContain('Scan now');
    expect(detail(scan(), agent())).not.toContain('Scan now');
  });

  it('has a row that names the pairs, or why there are none', () => {
    const row = (of: PairScan) => plain(text(renderToStaticMarkup(<ScanRow scan={of} agentName="Kinako" selected={false} onSelect={noop} />)));
    expect(row(scan())).toContain('Kinako AUTO Pairs chosen');
    expect(row(scan())).toContain('SUIUSDT, AVAXUSDT');
    expect(row(scan({ outcome: 'NO_PAIRS', changes: [] }))).toContain('288 pairs → 24 looked at → 0 picked');
    expect(row(scan({ outcome: 'FAILED', changes: [], detail: 'Slow down' }))).toContain('Slow down');
  });
});
