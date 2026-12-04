import { describe, expect, it } from 'vitest';
import { DEFAULT_ACCOUNT_CONFIG, type PaperAccount } from '@mochiprep/shared';
import { groupAccounts } from '../src/lib/accountGroups';

const account = (id: string, patch: Partial<PaperAccount>): PaperAccount => ({
  id,
  name: id,
  source: 'LIVE',
  venue: 'OKX_LIVE',
  exchangeUid: null,
  liveLimits: null,
  isDemo: false,
  initialBalance: '0',
  walletBalance: '0',
  usedMargin: '0',
  realizedPnl: '0',
  feesPaid: '0',
  fundingPaid: '0',
  config: DEFAULT_ACCOUNT_CONFIG,
  createdAt: 0,
  ...patch,
});

describe('groupAccounts', () => {
  it('groups a main account with the subs that report it, main first', () => {
    const groups = groupAccounts([account('sub', { exchangeUid: '2', masterUid: '1' }), account('main', { exchangeUid: '1' })]);
    expect(groups).toHaveLength(1);
    expect(groups[0]!.title).toBe('OKX · Main account 1');
    expect(groups[0]!.accounts.map((a) => a.id)).toEqual(['main', 'sub']);
  });

  it('never puts Demo and real-money accounts in one group', () => {
    const groups = groupAccounts([account('demo', { venue: 'OKX_DEMO', exchangeUid: '1' }), account('live', { exchangeUid: '1' })]);
    expect(groups.map((g) => g.title)).toEqual(['OKX demo · Main account 1', 'OKX · Main account 1']);
  });

  it('groups by the owner\'s name when no main account is known', () => {
    const groups = groupAccounts([
      account('a', { venue: 'BINANCE_LIVE', exchangeUid: '7', groupLabel: 'Desk A' }),
      account('b', { venue: 'BINANCE_LIVE', exchangeUid: '8', groupLabel: 'Desk A' }),
    ]);
    expect(groups).toHaveLength(1);
    expect(groups[0]!.title).toBe('Binance · Desk A');
  });

  it('lets a name override the master uid', () => {
    const groups = groupAccounts([
      account('main', { exchangeUid: '1' }),
      account('sub', { exchangeUid: '2', masterUid: '1', groupLabel: 'Desk A' }),
    ]);
    expect(groups.map((g) => [g.title, g.accounts.map((a) => a.id)])).toEqual([
      ['OKX · Main account 1', ['main']],
      ['OKX · Desk A', ['sub']],
    ]);
  });

  it('titles a group without a uid by its venue, and keeps first-appearance order', () => {
    const groups = groupAccounts([account('x', { venue: 'BYBIT_DEMO' }), account('p', { venue: 'PAPER', source: 'REPLAY' }), account('y', { venue: 'BYBIT_DEMO' })]);
    expect(groups.map((g) => [g.title, g.accounts.map((a) => a.id)])).toEqual([
      ['Bybit Demo', ['x', 'y']],
      ['Paper', ['p']],
    ]);
  });

  it('puts every paper account in one Paper group', () => {
    const groups = groupAccounts([account('p1', { venue: 'PAPER', source: 'REPLAY' }), account('p2', { venue: 'PAPER', source: 'REPLAY' })]);
    expect(groups.map((g) => g.title)).toEqual(['Paper']);
    expect(groups[0]!.accounts).toHaveLength(2);
  });
});
