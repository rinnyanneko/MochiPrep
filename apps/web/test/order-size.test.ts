import { describe, expect, it, vi } from 'vitest';
import type { Order } from '@mochiprep/shared';

const order = (clientOrderId: string): Order => ({ closePosition: true, quantity: '0.4', clientOrderId } as unknown as Order);

// The store reads `location` when it loads, so import after stubbing it.
async function load() {
  vi.stubGlobal('location', { hash: '' });
  return (await import('../src/components/trading')).orderSize;
}

describe('orderSize', () => {
  it('shows a per-fill stop its own quantity, not "Whole position"', async () => {
    expect((await load())(order('abc:fill:1'), false)).toBe('0.4');
  });
  it('says "Whole position" for a paper close-position order', async () => {
    expect((await load())(order('abc'), false)).toBe('Whole position');
  });
});
