import { describe, expect, it } from 'vitest';
import type { ArenaRow } from '@mochiprep/shared';
import { arenaCsv } from '../src/lib/arenaCsv';

const row = (over: Partial<ArenaRow>): ArenaRow => ({
  agentId: 'a1',
  agentName: 'Patient Mochi',
  accountId: 'acct',
  source: 'REPLAY',
  venue: 'PAPER',
  marketExchange: 'okx',
  isMock: false,
  providerName: 'DeepSeek',
  model: 'deepseek-flash',
  symbol: 'BTCUSDT',
  symbols: ['BTCUSDT', 'ETHUSDT'],
  status: 'WAITING',
  initialBalance: '10000',
  equity: '10500.5',
  attribution: 'ACCOUNT',
  pnl: '500.5',
  returnPct: 5.005,
  realizedPnl: '300',
  maxDrawdownPct: 2.5,
  winRatePct: 60,
  tradeCount: 5,
  decisionCount: 12,
  estimatedAiCost: '0.0123',
  curve: [],
  pnlCurve: [],
  ...over,
});

describe('arena CSV', () => {
  it('writes a header and one line per agent, with numbers unformatted', () => {
    const lines = arenaCsv([row({})]).split('\r\n');
    expect(lines[0]).toBe('Rank,Agent,Venue,Market,Pairs,Provider,Model,Status,Starting capital,Equity,Return %,P&L,Realized,Max drawdown %,Win rate %,Trades,Decisions,AI cost (USD),P&L basis');
    expect(lines[1]).toBe('1,Patient Mochi,PAPER,okx,BTCUSDT ETHUSDT,DeepSeek,deepseek-flash,WAITING,10000,10500.5,5.005,500.5,300,2.5,60,5,12,0.0123,ACCOUNT');
    expect(lines).toHaveLength(3);
    expect(lines[2]).toBe('');
  });

  it('leaves unknown values empty', () => {
    const line = arenaCsv([row({ returnPct: null, pnl: null, realizedPnl: null, maxDrawdownPct: null, winRatePct: null, estimatedAiCost: null })]).split('\r\n')[1];
    expect(line).toBe('1,Patient Mochi,PAPER,okx,BTCUSDT ETHUSDT,DeepSeek,deepseek-flash,WAITING,10000,10500.5,,,,,,5,12,,ACCOUNT');
  });

  it('keeps losses as numbers', () => {
    const line = arenaCsv([row({ pnl: '-500.5', realizedPnl: '-0.19', returnPct: -5.005, maxDrawdownPct: 7 })]).split('\r\n')[1];
    expect(line).toBe('1,Patient Mochi,PAPER,okx,BTCUSDT ETHUSDT,DeepSeek,deepseek-flash,WAITING,10000,10500.5,-5.005,-500.5,-0.19,7,60,5,12,0.0123,ACCOUNT');
  });

  it('gives an exchange row no starting capital, and names how its P&L is counted', () => {
    const line = arenaCsv([row({ venue: 'OKX_LIVE', initialBalance: '812.4', returnPct: null, attribution: 'AGENT' })]).split('\r\n')[1];
    expect(line).toBe('1,Patient Mochi,OKX_LIVE,okx,BTCUSDT ETHUSDT,DeepSeek,deepseek-flash,WAITING,,10500.5,,500.5,300,2.5,60,5,12,0.0123,AGENT');
  });

  it('quotes commas and quotes, and keeps a name from running as a spreadsheet formula', () => {
    const line = arenaCsv([row({ agentName: '=HYPERLINK("x"), "y"' })]).split('\r\n')[1];
    expect(line?.startsWith(`1,"'=HYPERLINK(""x""), ""y""",`)).toBe(true);
    expect(arenaCsv([row({ agentName: '-1' })]).split('\r\n')[1]?.startsWith("1,'-1,")).toBe(true);
  });
});
