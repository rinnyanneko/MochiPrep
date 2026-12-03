import { describe, expect, it } from 'vitest';
import { buildLabel } from '../src/lib/launcher';

describe('desktop update version labels', () => {
  it('displays the SemVer version and a short commit SHA', () => {
    expect(buildLabel({ version: '0.1.3-dev.42', commit: 'a1b2c3d'.padEnd(40, '0') }))
      .toBe('0.1.3-dev.42 · a1b2c3d');
  });

  it('shows only the version for legacy builds without a commit', () => {
    expect(buildLabel({ version: '1.0.0', commit: null })).toBe('1.0.0');
  });
});
