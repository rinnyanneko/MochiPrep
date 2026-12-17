import { describe, expect, it, vi } from 'vitest';
import { NOTIFY_EVENT_LABELS, deliveryOptions, parsePingIds, setDelivery, testSummary, type NotifyRouting } from '../src/components/NotificationsCard';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const on = { desktop: 'on', discord: 'on', telegram: 'on' } as const;
const routing: NotifyRouting = {
  agentPaused: on,
  syncLost: on,
  reconnectFailed: on,
  positionChanged: on,
  signalNew: on,
  ipRefused: on,
  pingDiscord: ['111'],
  pingTelegram: [],
  lookupPublicIp: false,
};

describe('notifications card', () => {
  it('names every event the backend can route', () => {
    expect(NOTIFY_EVENT_LABELS.map((e) => e.key)).toEqual(['agentPaused', 'syncLost', 'reconnectFailed', 'positionChanged', 'signalNew', 'ipRefused']);
  });

  it('saves a ping for one event and one destination', () => {
    const next = setDelivery(routing, 'syncLost', 'discord', 'ping');
    expect(next.syncLost).toEqual({ desktop: 'on', discord: 'ping', telegram: 'on' });
    expect(next.agentPaused).toEqual(on);
    expect(routing.syncLost.discord).toBe('on');
  });

  it('offers only off and on for the desktop column', () => {
    expect(deliveryOptions('desktop')).toEqual(['off', 'on']);
    expect(deliveryOptions('discord')).toEqual(['off', 'on', 'ping']);
    expect(deliveryOptions('telegram')).toEqual(['off', 'on', 'ping']);
  });

  it('reads ping ids from a comma list', () => {
    expect(parsePingIds(' 111, 222 ,,333 ')).toEqual(['111', '222', '333']);
    expect(parsePingIds('')).toEqual([]);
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
