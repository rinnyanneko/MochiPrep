import { describe, expect, it, vi } from 'vitest';
import { NOTIFY_EVENT_LABELS, testSummary } from '../src/components/NotificationsCard';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

describe('notifications card', () => {
  it('names every event the backend can switch off', () => {
    expect(NOTIFY_EVENT_LABELS.map((e) => e.key)).toEqual(['agentPaused', 'syncLost', 'reconnectFailed', 'positionChanged']);
  });

  it('summarizes a test send per channel', () => {
    expect(
      testSummary([
        { channel: 'discord', ok: true, error: null },
        { channel: 'telegram', ok: false, error: 'HTTP 401' },
      ]),
    ).toBe('Discord: sent · Telegram: failed (HTTP 401)');
  });
});
