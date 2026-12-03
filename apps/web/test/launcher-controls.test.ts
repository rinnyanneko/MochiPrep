import { describe, expect, it } from 'vitest';
import { commitUrl } from '../src/lib/launcher';

describe('desktop commit links', () => {
  it('links to the full commit SHA in the MochiPrep repository', () => {
    const sha = 'a1b2c3d'.padEnd(40, '0');
    expect(commitUrl(sha)).toBe(`https://github.com/rinnyanneko/MochiPrep/commit/${sha}`);
  });

  it('omits links for missing or invalid commit data', () => {
    expect(commitUrl(null)).toBeNull();
    expect(commitUrl('a1b2c3d')).toBeNull();
    expect(commitUrl('https://example.org/')).toBeNull();
  });
});
