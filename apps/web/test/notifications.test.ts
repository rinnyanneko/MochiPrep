import { describe, expect, it, vi } from 'vitest';
import { NOTIFY_EVENT_LABELS, SaveGate, deliveryOf, deliveryOptions, parsePingIds, pingDraft, pluginOptions, setDelivery, setPluginDelivery, testSummary, type NotifyRouting } from '../src/components/NotificationsCard';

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

  it('offers only what the destination can do', () => {
    const place = { key: 'acme/dm', plugin: 'Acme', name: 'Me', private: true };
    expect(pluginOptions({ ...place, deliveries: ['ping'] }, 'off')).toEqual(['off', 'ping']);
    expect(pluginOptions({ ...place, deliveries: ['on', 'ping'] }, 'on')).toEqual(['off', 'on', 'ping']);
    // One saved earlier that it no longer offers still shows as what is saved.
    expect(pluginOptions({ ...place, deliveries: ['ping'] }, 'on')).toEqual(['off', 'on', 'ping']);
  });

  it('reads a missing plugin route as off', () => {
    expect(deliveryOf(routing.syncLost, 'acme/c1')).toBe('off');
    expect(deliveryOf({ ...on, plugins: { 'acme/c1': 'ping' } }, 'acme/c1')).toBe('ping');
  });

  it('keeps routes of destinations that are not shown', () => {
    const saved: NotifyRouting = { ...routing, syncLost: { ...on, plugins: { 'acme/gone': 'ping' } } };
    const next = setPluginDelivery(saved, 'syncLost', 'acme/c1', 'on');
    expect(next.syncLost).toEqual({ ...on, plugins: { 'acme/gone': 'ping', 'acme/c1': 'on' } });
    expect(next.agentPaused).toEqual(on);
    expect(setDelivery(next, 'syncLost', 'discord', 'off').syncLost.plugins).toEqual(next.syncLost.plugins);
    expect(saved.syncLost.plugins).toEqual({ 'acme/gone': 'ping' });
  });

  it('reads ping ids from a comma list', () => {
    expect(parsePingIds(' 111, 222 ,,333 ')).toEqual(['111', '222', '333']);
    expect(parsePingIds('')).toEqual([]);
  });

  it('keeps ping ids being typed when another save reloads the card', () => {
    expect(pingDraft('111, 22', true, ['111'])).toBe('111, 22');
    expect(pingDraft('', false, ['111', '222'])).toBe('111, 222');
    expect(pingDraft('old', false, [])).toBe('');
  });

  it('ignores settings loaded while a save is in flight', () => {
    const gate = new SaveGate();
    expect(gate.acceptsLoad()).toBe(true);
    gate.begin();
    gate.begin();
    gate.end();
    expect(gate.acceptsLoad()).toBe(false);
    gate.end();
    expect(gate.acceptsLoad()).toBe(true);
    gate.end();
    expect(gate.acceptsLoad()).toBe(true);
  });

  it('summarizes a test send per channel', () => {
    expect(
      testSummary([
        { channel: 'discord', ok: true, error: null },
        { channel: 'telegram', ok: false, error: 'HTTP 401' },
      ]),
    ).toBe('Discord: sent · Telegram: failed (HTTP 401)');
    // A plugin's place is named as its column is.
    const places = [{ key: 'acme/c1', plugin: 'Acme', name: 'Alerts', private: false, deliveries: ['on' as const] }];
    expect(testSummary([{ channel: 'acme/c1', ok: true, error: null }], places)).toBe('Acme · Alerts: sent');
  });
});
