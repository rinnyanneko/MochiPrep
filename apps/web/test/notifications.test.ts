import { describe, expect, it, vi } from 'vitest';
import { NOTIFY_EVENT_LABELS, SaveGate, deliveryOf, deliveryOptions, parsePingIds, pluginOptions, setDelivery, setFeed, setPluginDelivery, testSummary, type NotifyRouting } from '../src/components/NotificationsCard';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const on = { desktop: 'on', discord: 'on' } as const;
const routing: NotifyRouting = {
  agentPaused: on,
  syncLost: on,
  reconnectFailed: on,
  positionChanged: on,
  signalNew: on,
  ipRefused: on,
  pingDiscord: ['111'],
  lookupPublicIp: false,
};

describe('notifications card', () => {
  it('names every event the backend can route', () => {
    expect(NOTIFY_EVENT_LABELS.map((e) => e.key)).toEqual(['agentPaused', 'syncLost', 'reconnectFailed', 'positionChanged', 'signalNew', 'ipRefused']);
  });

  it('saves a ping for one event and one destination', () => {
    const next = setDelivery(routing, 'syncLost', 'discord', 'ping');
    expect(next.syncLost).toEqual({ desktop: 'on', discord: 'ping' });
    expect(next.agentPaused).toEqual(on);
    expect(routing.syncLost.discord).toBe('on');
  });

  it('offers only off and on for the desktop column', () => {
    expect(deliveryOptions('desktop')).toEqual(['off', 'on']);
    expect(deliveryOptions('discord')).toEqual(['off', 'on', 'ping']);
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

  it('switches one event of the RSS feed, and leaves the other places alone', () => {
    const first = setFeed(routing, 'syncLost', 'on');
    expect(first).toEqual({ ...routing, rss: ['syncLost'] });
    const second = setFeed(setFeed(first, 'agentPaused', 'on'), 'agentPaused', 'on');
    expect(second.rss).toEqual(['syncLost', 'agentPaused']);
    expect(setFeed(second, 'syncLost', 'off').rss).toEqual(['agentPaused']);
    expect(setFeed(routing, 'syncLost', 'off').rss).toEqual([]);
  });

  it('reads ping ids from a comma list', () => {
    expect(parsePingIds(' 111, 222 ,,333 ')).toEqual(['111', '222', '333']);
    expect(parsePingIds('')).toEqual([]);
  });

  it('sends overlapping saves one at a time, and shows only what the last one says', async () => {
    const gate = new SaveGate();
    const sent: string[] = [];
    const answers: Record<string, (answer: string) => void> = {};
    const save = (name: string) => () => {
      sent.push(name);
      return new Promise<string>((answer) => (answers[name] = answer));
    };
    expect(gate.acceptsLoad()).toBe(true);
    const first = gate.run(save('first'));
    const second = gate.run(save('second'));
    await Promise.resolve();
    // The second is a whole routing too: sent now, it could be stored before the first.
    expect(sent).toEqual(['first']);
    answers.first!('1');
    expect(await first).toEqual({ value: '1', latest: false });
    expect(gate.acceptsLoad()).toBe(false);
    expect(sent).toEqual(['first', 'second']);
    answers.second!('2');
    expect(await second).toEqual({ value: '2', latest: true });
    expect(gate.acceptsLoad()).toBe(true);
  });

  it('sends the next save after one that failed', async () => {
    const gate = new SaveGate();
    const failed = gate.run(() => Promise.reject(new Error('offline')));
    const next = gate.run(() => Promise.resolve('stored'));
    await expect(failed).rejects.toThrow('offline');
    expect(await next).toEqual({ value: 'stored', latest: true });
    expect(gate.acceptsLoad()).toBe(true);
  });

  it('summarizes a test send per channel', () => {
    expect(
      testSummary([
        { channel: 'discord', ok: true, error: null },
        { channel: 'acme/c1', ok: false, error: 'HTTP 401' },
      ]),
    ).toBe('Discord: sent · acme/c1: failed (HTTP 401)');
    // A plugin's place is named as its column is.
    const places = [{ key: 'acme/c1', plugin: 'Acme', name: 'Alerts', private: false, deliveries: ['on' as const] }];
    expect(testSummary([{ channel: 'acme/c1', ok: true, error: null }], places)).toBe('Acme · Alerts: sent');
    expect(testSummary([{ channel: 'rss', ok: true, error: null }])).toBe('RSS: sent');
  });
});
