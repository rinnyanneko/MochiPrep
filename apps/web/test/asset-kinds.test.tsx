import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import type { AssetKind, InstrumentSpecification } from '@mochiprep/shared';
import { PairPicker } from '../src/components/PairPicker';
import { assetKindOf, groupByKind } from '../src/lib/assets';

const kinds: Record<string, AssetKind> = { TSLAUSDT: 'EQUITY', SPYUSDT: 'EQUITY', XAUUSDT: 'COMMODITY' };
const kindOf = (symbol: string): AssetKind => kinds[symbol] ?? 'CRYPTO';

describe('asset kinds', () => {
  it('reads a spec without a kind as crypto', () => {
    expect(assetKindOf(undefined)).toBe('CRYPTO');
    expect(assetKindOf({ symbol: 'BTCUSDT' } as InstrumentSpecification)).toBe('CRYPTO');
    expect(assetKindOf({ symbol: 'TSLAUSDT', assetKind: 'EQUITY' } as InstrumentSpecification)).toBe('EQUITY');
  });

  it('groups crypto first, keeping each group in the given order', () => {
    expect(groupByKind(['XAUUSDT', 'TSLAUSDT', 'BTCUSDT', 'SPYUSDT', 'ETHUSDT'], kindOf)).toEqual([
      { kind: 'CRYPTO', symbols: ['BTCUSDT', 'ETHUSDT'] },
      { kind: 'EQUITY', symbols: ['TSLAUSDT', 'SPYUSDT'] },
      { kind: 'COMMODITY', symbols: ['XAUUSDT'] },
    ]);
    expect(groupByKind(['BTCUSDT'], kindOf)).toEqual([{ kind: 'CRYPTO', symbols: ['BTCUSDT'] }]);
  });

  it('gives each kind its own row in the pair picker, and none for crypto alone', () => {
    const noop = () => undefined;
    const mixed = renderToStaticMarkup(<PairPicker options={['BTCUSDT', 'TSLAUSDT', 'XAUUSDT']} value={['TSLAUSDT']} onChange={noop} kindOf={kindOf} />);
    expect(mixed).toContain('aria-label="Crypto"');
    expect(mixed).toContain('aria-label="Stocks and ETFs"');
    expect(mixed).toContain('aria-label="Commodities"');
    const crypto = renderToStaticMarkup(<PairPicker options={['BTCUSDT', 'ETHUSDT']} value={[]} onChange={noop} kindOf={kindOf} />);
    expect(crypto).not.toContain('role="group"');
  });
});
