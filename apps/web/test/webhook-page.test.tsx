import { renderToStaticMarkup } from 'react-dom/server';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { savePings, webhookState, WebhookView } from '../src/components/WebhookPage';
import type { NotificationSettings, NotifyRouting } from '../src/components/NotificationsCard';
import { api } from '../src/lib/api';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const on = { desktop: 'on', discord: 'on' } as const;
const routing: NotifyRouting = {
  agentPaused: on, syncLost: on, reconnectFailed: on, positionChanged: on, signalNew: on, ipRefused: on,
  pingDiscord: ['111'],
  lookupPublicIp: false,
};
const settings: NotificationSettings = { discord: true, rss: null, routing, locked: false, unreadable: [], plugins: [] };
const noop = () => undefined;
const done = async () => true;
const view = (over: Partial<NotificationSettings>) =>
  renderToStaticMarkup(<WebhookView settings={{ ...settings, ...over }} busy={false} onSave={done} onRemove={noop} onSavePings={noop} />);

describe('Discord webhook page', () => {
  it('asks for the URL until there is one, then for whom to ping', () => {
    const empty = view({ discord: false });
    expect(empty).toContain('Webhook URL');
    expect(empty).not.toContain('Ping these Discord user ids');
    expect(empty).not.toContain('Remove webhook');
    const saved = view({});
    expect(saved).not.toContain('Webhook URL');
    expect(saved).toContain('Remove webhook');
    expect(saved).toContain('value="111"');
  });

  it('changes nothing while the master password is locked', () => {
    for (const discord of [true, false]) {
      const text = view({ discord, locked: true });
      expect(text).toContain('Unlock your master password');
      for (const field of text.match(/<(input|button)[^>]*>/g)!) expect(field).toContain('disabled=""');
    }
  });

  it('says when a saved webhook cannot be read, and still removes it', () => {
    const text = view({ unreadable: ['discord'] });
    expect(text).toContain('could not be read');
    expect(/<button[^>]*>(?:(?!<\/button>).)*Remove webhook/s.exec(text)![0]).not.toContain('disabled=""');
  });

  it('says in the list whether it is set up', () => {
    expect(webhookState(settings).text).toBe('Set up');
    expect(webhookState({ ...settings, discord: false }).text).toBe('Not set up');
    expect(webhookState({ ...settings, unreadable: ['discord'] }).text).toBe('Unreadable');
  });

  describe('saving whom to ping', () => {
    beforeEach(() => vi.restoreAllMocks());

    it('keeps events changed on the other page since this one was read', async () => {
      // This page stays mounted while Settings > Notifications is open.
      const changed = { ...routing, syncLost: { desktop: 'off', discord: 'on' } as const };
      vi.spyOn(api, 'get').mockResolvedValue({ ...settings, routing: changed });
      const put = vi.spyOn(api, 'put').mockResolvedValue(settings);
      await savePings(['222']);
      expect(put).toHaveBeenCalledWith('/settings/notifications/routing', { ...changed, pingDiscord: ['222'] });
    });
  });
});
