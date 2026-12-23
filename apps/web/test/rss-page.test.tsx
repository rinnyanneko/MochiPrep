import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import type { NotificationSettings, NotifyRouting } from '../src/components/NotificationsCard';
import { parsePort, rssState, RssView, ShownLinks, type RssLink } from '../src/components/RssPage';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const on = { desktop: 'on', discord: 'on' } as const;
const routing: NotifyRouting = {
  agentPaused: on, syncLost: on, reconnectFailed: on, positionChanged: on, signalNew: on, ipRefused: on,
  pingDiscord: [],
  lookupPublicIp: false,
};
const off: NotificationSettings = { discord: false, rss: null, routing, locked: false, unreadable: [], plugins: [] };
const running = { port: 8790, problem: null };
const links: RssLink[] = [
  { network: 'Wi-Fi', url: 'http://192.168.1.20:8790/rss/the-key' },
  { network: null, url: 'http://127.0.0.1:8790/rss/the-key' },
];
const noop = () => undefined;
const view = (over: Partial<NotificationSettings>, shown: RssLink[] | null = null) =>
  renderToStaticMarkup(
    <RssView settings={{ ...off, ...over }} busy={false} links={shown} onPort={noop} onTurnOff={noop} onShow={noop} onHide={noop} onCopy={noop} onNewLink={noop} />,
  );
/** The opening tag of the button saying `name`. */
const button = (text: string, name: string) => (text.match(/<button.*?<\/button>/gs) ?? []).find((b) => b.includes(name))?.match(/^<button[^>]*>/)![0];

describe('RSS feed page', () => {
  it('offers the usual port while off, and warns before it is turned on', () => {
    const text = view({});
    expect(text).toContain('value="8788"');
    expect(button(text, 'Turn on')).not.toContain('disabled=""');
    expect(text).toContain('they are not encrypted on the way');
    expect(text).toContain('choose private networks');
    for (const later of ['Turn off', 'Show the link', 'Make a new link']) expect(text).not.toContain(later);
  });

  it('hides the link until it is asked for, then names each network', () => {
    const hidden = view({ rss: running });
    expect(hidden).toContain('value="8790"');
    expect(button(hidden, 'Save')).toContain('disabled=""');
    expect(hidden).toContain('Show the link');
    const shown = view({ rss: running }, links);
    expect(shown).toContain('http://192.168.1.20:8790/rss/the-key');
    expect(shown).toMatch(/Wi-Fi.*Only on this computer/s);
    expect(shown).toContain('aria-label="Copy the link for Wi-Fi"');
    for (const text of [hidden, shown]) {
      expect(text).toContain('Make a new link');
      expect(button(text, 'Turn off')).not.toContain('disabled=""');
      expect(text).toContain('they are not encrypted on the way');
    }
  });

  it('says why the port could not be opened, and can ask for it again', () => {
    const text = view({ rss: { port: 8790, problem: 'Port 8790 is already used by another program.' } });
    expect(text).toContain('Port 8790 is already used');
    expect(button(text, 'Save')).not.toContain('disabled=""');
  });

  it('changes nothing while the master password is locked', () => {
    for (const rss of [null, { port: null, problem: null }]) {
      const text = view({ rss, locked: true });
      expect(text).toContain('Unlock your master password');
      expect(text).not.toContain('Show the link');
      for (const field of text.match(/<(input|button)[^>]*>/g)!) expect(field).toContain('disabled=""');
    }
  });

  it('can only be turned off when its saved settings cannot be read', () => {
    const text = view({ rss: { port: null, problem: null }, unreadable: ['rss'] });
    expect(text).toContain('could not be read');
    expect(text.match(/<button/g)).toHaveLength(1);
    expect(button(text, 'Turn off')).not.toContain('disabled=""');
  });

  it('says in the list how it is', () => {
    const state = (over: Partial<NotificationSettings>) => rssState({ ...off, ...over }).text;
    expect(state({})).toBe('Off');
    expect(state({ rss: running })).toBe('On');
    expect(state({ rss: { port: 8790, problem: 'Port 8790 is taken' } })).toBe('Not available');
    expect(state({ rss: { port: null, problem: null }, locked: true })).toBe('Locked');
    expect(state({ rss: { port: null, problem: null }, unreadable: ['rss'] })).toBe('Unreadable');
  });

  describe('the links on screen', () => {
    const setup = (read: () => Promise<RssLink[]>) => {
      const seen: (RssLink[] | null)[] = [];
      return { seen, shown: new ShownLinks(read, (now) => seen.push(now)) };
    };

    it('are read again after a change only while they are shown', async () => {
      const read = vi.fn(async () => links);
      const { seen, shown } = setup(read);
      await shown.refresh();
      expect(read).not.toHaveBeenCalled();
      await shown.show();
      await shown.refresh();
      expect(read).toHaveBeenCalledTimes(2);
      expect(seen).toEqual([null, null, links, null, links]);
    });

    it('stay hidden when Hide is pressed before the answer comes', async () => {
      let answer: (now: RssLink[]) => void = noop;
      const { seen, shown } = setup(() => new Promise((resolve) => (answer = resolve)));
      const showing = shown.show();
      shown.hide();
      answer(links);
      await showing;
      expect(seen).toEqual([null, null]);
    });

    it('are gone when the new ones cannot be read', async () => {
      const read = vi.fn(async () => links);
      const { seen, shown } = setup(read);
      await shown.show();
      read.mockRejectedValueOnce(new Error('offline'));
      await expect(shown.refresh()).rejects.toThrow('offline');
      expect(seen.at(-1)).toBeNull();
      // And a later change does not bring them up unasked.
      await shown.refresh();
      expect(seen.at(-1)).toBeNull();
    });
  });

  it('takes the ports the backend takes', () => {
    expect(parsePort(' 8788 ')).toBe(8788);
    expect(parsePort('1024')).toBe(1024);
    expect(parsePort('65535')).toBe(65535);
    for (const bad of ['', '80', '1023', '65536', '99999', '8788.5', '-8788', '0x2254', '8e3', 'port']) expect(parsePort(bad)).toBeNull();
  });
});
