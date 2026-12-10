import { describe, expect, it } from 'vitest';
import { returnPct } from '../src/lib/returns';

const account = (venue: 'PAPER' | 'OKX_LIVE' | 'OKX_DEMO', initialBalance: string, equity: string) => ({
  venue,
  initialBalance,
  balance: { equity },
});

describe('return against starting capital', () => {
  it('measures a paper account against its starting capital', () => {
    expect(returnPct([account('PAPER', '10000', '10500')])).toBeCloseTo(5);
    expect(returnPct([account('PAPER', '10000', '9000'), account('PAPER', '10000', '11000')])).toBeCloseTo(0);
  });

  it('gives no return for an exchange account, whose first-seen equity is not starting capital', () => {
    // An OKX account connected while empty recorded 6.2e-10 USDT, then was funded to 46.07.
    expect(returnPct([account('OKX_LIVE', '0.0000000006219917', '46.07')])).toBeNaN();
    expect(returnPct([account('OKX_DEMO', '5000', '5100')])).toBeNaN();
  });

  it('gives no return once any account in the set is on an exchange', () => {
    expect(returnPct([account('PAPER', '10000', '10500'), account('OKX_LIVE', '50', '46')])).toBeNaN();
  });

  it('gives no return without starting capital', () => {
    expect(returnPct([])).toBeNaN();
    expect(returnPct([account('PAPER', '0', '10')])).toBeNaN();
  });
});
