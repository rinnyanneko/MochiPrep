import { describe, expect, it } from 'vitest';
import { parseRoute } from '../src/lib/route';

describe('parseRoute', () => {
  it.each([
    ['', 'dashboard', null],
    ['#trading', 'trading', null],
    ['#trading/orders', 'trading', 'orders'],
    ['#history/fills', 'history', 'fills'],
    ['#ai', 'ai', null],
    ['#ai/arena', 'ai', 'arena'],
    // The store passes a place it goes to, without the sign.
    ['ai/arena', 'ai', 'arena'],
    ['#ai/nothing', 'ai', null],
    ['#settings/security', 'settings', 'security'],
    ['#paper', 'trading', null],
    ['#markets', 'trading', null],
    ['#agents', 'ai', 'agents'],
    ['#arena', 'ai', 'arena'],
    ['#history', 'history', null],
    ['#toString', 'dashboard', null],
    ['#nothing/at/all', 'dashboard', null],
  ])('%s opens %s, tab %s', (hash, page, tab) => {
    expect(parseRoute(hash)).toEqual({ page, tab });
  });
});
