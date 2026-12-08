import { describe, expect, it, vi } from 'vitest';
import { MAX_SYNC_GRACE_SECONDS, parseSyncGrace } from '../src/pages/Settings';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

describe('sync grace period field', () => {
  it('accepts whole seconds from 0 to the maximum', () => {
    expect(parseSyncGrace('0')).toBe(0);
    expect(parseSyncGrace('60')).toBe(60);
    expect(parseSyncGrace(String(MAX_SYNC_GRACE_SECONDS))).toBe(MAX_SYNC_GRACE_SECONDS);
  });

  it('refuses what the server would refuse', () => {
    for (const text of ['', ' ', '-1', '1.5', 'abc', String(MAX_SYNC_GRACE_SECONDS + 1)]) {
      expect(parseSyncGrace(text)).toBeNull();
    }
  });
});
