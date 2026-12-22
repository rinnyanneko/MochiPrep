import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { InstalledIntegration } from '@mochiprep/shared';
import { IntegrationsView } from '../src/components/IntegrationsCard';
import { AccessEditor, IntegrationPage, changedValues, cleanAccess, without } from '../src/components/IntegrationPage';
import { activate } from '../src/lib/i18n';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});
afterEach(() => activate('en', {}));

const noop = () => undefined;
const done = async () => true;
const plugin: InstalledIntegration = {
  id: 'acme',
  name: 'Acme Chat',
  version: '0.3.1',
  official: false,
  keyId: 'BBBB444455556666',
  publisherKey: 'RWRfullpublisherkeyline',
  enabled: true,
  scopes: ['notify'],
  domains: ['api.acme.example'],
  configFields: [
    { name: 'token', label: 'Bot token', secret: true, help: 'From the portal' },
    { name: 'room', label: 'Room', secret: false, optional: true, section: 'Posting' },
    { name: 'limit', label: 'Limit', secret: false, type: 'number', default: '3', min: 1, max: 9 },
    { name: 'loud', label: 'Loud', secret: false, type: 'toggle', default: 'false' },
    { name: 'size', label: 'Size', secret: false, type: 'select', default: 's', options: [{ value: 's', label: 'Small' }, { value: 'l', label: 'Large' }] },
  ],
  translations: { 'zh-Hant': { 'Bot token': '機器人權杖', Posting: '發送', Small: '小' } },
  configured: ['token'],
  values: {},
  access: { users: [{ id: '42', label: 'Me', ping: true }], chats: [{ id: '-100', label: 'Alerts' }], open: ['chart'] },
  destinations: [],
  state: 'running',
};

const html = (node: React.ReactElement) => renderToStaticMarkup(node).replaceAll('&#x27;', "'").replaceAll('&gt;', '>');
const actions = { onEnable: noop, onRetry: noop, onRemove: noop, onConfigure: done, onAccess: done };
const page = (over: Partial<InstalledIntegration> = {}, locked = false) =>
  html(<IntegrationPage plugin={{ ...plugin, ...over }} locked={locked} busy={false} hidden={false} onBack={noop} {...actions} />);
const input = (text: string, label: string) => new RegExp(`<(?:input|select)[^>]*aria-label="${label}"[^>]*>`).exec(text)![0];

describe("an integration plugin's page", () => {
  it('draws every kind of field with its saved value or default', () => {
    const fresh = page();
    expect(input(fresh, 'Room')).toContain('value=""');
    expect(input(fresh, 'Limit')).toContain('placeholder="3"');
    expect(input(fresh, 'Loud')).not.toContain('checked');
    expect(fresh).toContain('<option value="s" selected="">Small</option>');
    expect(fresh).toContain('From the portal');
    expect(fresh).toContain('Posting');
    const saved = page({ values: { room: 'lobby', limit: '7', loud: 'true', size: 'l' } });
    expect(input(saved, 'Room')).toContain('value="lobby"');
    expect(input(saved, 'Limit')).toContain('value="7"');
    expect(input(saved, 'Loud')).toContain('checked');
    expect(saved).toContain('<option value="l" selected="">Large</option>');
  });

  it('never shows a saved secret', () => {
    const token = input(page(), 'Bot token');
    expect(token).toContain('type="password"');
    expect(token).toContain('value=""');
    expect(token).toContain('placeholder="Saved"');
    expect(input(page({ configured: [] }), 'Bot token')).not.toContain('Saved');
  });

  it('saves only what changed, and never sends an untouched secret', () => {
    const saved = { ...plugin, values: { room: 'lobby', limit: '7' } };
    expect(changedValues({}, saved)).toEqual({});
    expect(changedValues({ token: '  ', room: ' lobby ', loud: 'false', size: 's' }, saved)).toEqual({});
    expect(changedValues({ token: ' abc ', loud: 'true', size: 'l' }, saved)).toEqual({ token: 'abc', loud: 'true', size: 'l' });
    // An empty one goes back to nothing, or to its default.
    expect(changedValues({ room: '', limit: ' ' }, saved)).toEqual({ room: '', limit: '' });
    // Typed before an update dropped the field: the backend would refuse the whole save.
    expect(changedValues({ token: 'abc', room: 'hall' }, { ...saved, configFields: plugin.configFields.slice(0, 1) })).toEqual({ token: 'abc' });
  });

  it('takes a field named like something every object has', () => {
    const configFields = [{ name: 'constructor', label: 'Builder', secret: false }];
    expect(input(page({ configFields }), 'Builder')).toContain('value=""');
    expect(changedValues({ constructor: 'me' } as unknown as Record<string, string>, { ...plugin, configFields })).toEqual({ constructor: 'me' });
    const proto = [{ name: '__proto__', label: 'Origin', secret: false }];
    const changed = changedValues(Object.fromEntries([['__proto__', 'me']]), { ...plugin, configFields: proto });
    expect(JSON.stringify(changed)).toBe('{"__proto__":"me"}');
  });

  it('forgets what was typed in a cleared field only', () => {
    expect(without({ token: 'abc', room: 'hall' }, 'token')).toEqual({ room: 'hall' });
    expect(without({ room: 'hall' }, 'token')).toEqual({ room: 'hall' });
  });

  it('offers to clear only a saved secret that may stay empty', () => {
    expect(page()).not.toContain('Clear Bot token');
    const configFields = [{ ...plugin.configFields[0]!, optional: true }];
    expect(page({ configFields })).toContain('aria-label="Clear Bot token"');
    expect(page({ configFields, configured: [] })).not.toContain('Clear Bot token');
  });

  it('links the invite address and nothing else in a reason', () => {
    const reason = (text: string) => /data-testid="connection-reason">(.*?)<\/p>/s.exec(page({ connection: { state: 'connected', reason: text } }))![1]!;
    const invite = 'https://discord.com/oauth2/authorize?client_id=900&scope=bot+applications.commands&permissions=52224';
    const escaped = invite.replaceAll('&', '&amp;');
    expect(reason(`Add it: ${invite} Then wait.`)).toMatch(/^Add it: <a [^>]*>[^<]*<\/a> Then wait\.$/);
    expect(reason(invite)).toContain(`href="${escaped}" target="_blank" rel="noreferrer">${escaped}</a>`);
    for (const other of ['https://discord.com/login', 'https://discord.com.evil.example/oauth2/authorize?client_id=1', 'http://discord.com/oauth2/authorize?a=1', 'javascript:alert(1)', 'plain']) {
      expect(reason(other), other).not.toContain('<a');
    }
    expect(reason(`${invite}"><script>`)).not.toContain('<script>');
  });

  it('explains where a Discord id comes from, only for the official plugin', () => {
    expect(page({ id: 'discord', official: true })).toContain('Copy User ID');
    expect(page({ id: 'discord', official: true })).toContain('docs/DISCORD.md');
    expect(page({ id: 'discord' })).not.toContain('Copy User ID');
    expect(page({ official: true })).not.toContain('Copy User ID');
  });

  it('explains where Telegram ids come from, only for the official plugin', () => {
    const official = page({ id: 'telegram', official: true });
    expect(official).toContain('Write to your bot in a private chat');
    expect(official).toContain('starts with -');
    expect(official).toContain('docs/TELEGRAM.md');
    expect(official).not.toContain('Copy User ID');
    expect(page({ id: 'telegram' })).not.toContain('Write to your bot');
    expect(page({ id: 'telegram' })).not.toContain('starts with -');
    expect(page({ id: 'discord', official: true })).not.toContain('Write to your bot');
  });

  it('shows the translation for the language in use, else English', () => {
    expect(page()).not.toContain('機器人權杖');
    activate('zh-Hant', {});
    const text = page();
    for (const shown of ['機器人權杖', '發送', '小', 'Large', 'From the portal']) expect(text).toContain(shown);
    activate('ja', {});
    expect(page()).toContain('Bot token');
    // A text named like something every object has.
    expect(page({ configFields: [{ name: 'a', label: 'constructor', secret: false }], translations: { ja: {} } })).toContain('constructor');
  });

  it('shows a plugin text as text, not as a link or markup', () => {
    const help = '<a href="https://evil.example">Log in</a> https://evil.example';
    const text = renderToStaticMarkup(
      <IntegrationPage plugin={{ ...plugin, configFields: [{ name: 'a', label: '<b>A</b>', secret: false, help }] }} locked={false} busy={false} hidden={false} onBack={noop} {...actions} />,
    );
    expect(text).not.toContain('<a');
    expect(text).not.toContain('<b>');
    expect(text).toContain('&lt;a href=');
  });

  it('says whose questions a third-party plugin asks', () => {
    const warning = 'These questions are from the publisher of this plugin, not from MochiPrep.';
    expect(page()).toContain(warning);
    expect(page({ official: true })).not.toContain(warning);
    expect(page({ configFields: [] })).not.toContain('Plugin settings');
  });

  it('keeps access, permissions and removal outside the plugin part', () => {
    const text = page();
    const at = (what: string) => text.indexOf(what);
    const part = /<section data-testid="integration-config">.*?<\/section>/s.exec(text)![0];
    for (const own of ['People', 'Allowed to', 'Remove', 'Says it connects to', 'Full publisher key']) expect(part, own).not.toContain(own);
    expect(part).toContain('From the portal');
    expect(text.split('From the portal')).toHaveLength(2);
    expect(at('integration-config')).toBeGreaterThan(at('Running'));
    expect(at('People')).toBeGreaterThan(at('integration-config'));
    expect(at('Allowed to')).toBeGreaterThan(at('People'));
  });

  it('shows why a plugin is not connected, and what to do', () => {
    const refused = page({ connection: { state: 'refused', reason: 'No such bot' } });
    for (const shown of ['Refused', 'No such bot', 'Retry']) expect(refused).toContain(shown);
    expect(page({ connection: { state: 'connected' } })).not.toContain('Retry');
    expect(page({ state: 'crashed', problem: 'It kept stopping' })).toContain('It kept stopping');
    const locked = page({ state: 'locked', configured: [] }, true);
    expect(locked).toContain('Unlock your master password to start this plugin or change its settings.');
    expect(input(locked, 'Room')).toContain('disabled=""');
  });

  it('keeps what was typed when going back to the list', () => {
    // Every page stays in the document, so its form keeps what it holds.
    const view = (open: string | null) => html(<IntegrationsView catalog={null} onInstall={noop} list={{ installed: [plugin], locked: false }} busy={false} open={open} onOpen={noop} {...actions} />);
    for (const [open, hidden] of [[null, true], ['acme', false]] as const) {
      const text = view(open);
      expect(text).toContain('aria-label="Room"');
      expect(/<div[^>]*data-testid="integration-page"[^>]*>/.exec(text)![0].includes('hidden=""')).toBe(hidden);
      expect(/<div[^>]*data-testid="integrations"[^>]*>/.exec(text)![0].includes('hidden=""')).toBe(!hidden);
    }
  });

  it('lists who may use it and warns about chats', () => {
    const text = html(<AccessEditor access={plugin.access} busy={false} onSave={done} />);
    expect(text).toContain('value="42"');
    expect(text).toContain('value="-100"');
    expect(text).toContain('Everyone in an allowed group sees the answers');
    // Nothing changed yet.
    expect(/<button[^>]*>Save access<\/button>/.exec(text)![0]).toContain('disabled=""');
  });

  it('drops rows left empty and trims the rest', () => {
    expect(
      cleanAccess({
        users: [{ id: ' 42 ', label: ' Me ', ping: true }, { id: ' ', label: '', ping: false }],
        chats: [{ id: '', label: '' }, { id: '', label: 'Forgot the id' }],
        open: [],
      }),
    ).toEqual({ users: [{ id: '42', label: 'Me', ping: true }], chats: [{ id: '', label: 'Forgot the id' }], open: [] });
  });

  it('saves the commands opened to everyone with the list', () => {
    const text = html(<AccessEditor access={{ ...plugin.access, open: ['chart', 'trades'] }} busy={false} onSave={done} />);
    expect(text).toContain('Who else can use what');
    expect(text).toContain('Commands that trade or talk to agents always need the list.');
    const box = (name: string) => new RegExp(`<input[^>]*aria-label="${name}"[^>]*>`).exec(text)![0];
    expect(box('Market chart')).toContain('checked=""');
    expect(box('Recent trades')).toContain('checked=""');
    expect(box('Status')).not.toContain('checked=""');
    // Kept in one order, and only what can be opened.
    expect(cleanAccess({ users: [], chats: [], open: ['trades', 'close', 'chart'] }).open).toEqual(['chart', 'trades']);
  });

  it('offers no switch for commands that trade', () => {
    const text = html(<AccessEditor access={plugin.access} busy={false} onSave={done} />);
    const boxes = text.match(/<input type="checkbox"[^>]*aria-label="[^"]*"/g) ?? [];
    const labels = boxes.map((box) => /aria-label="([^"]*)"/.exec(box)![1]);
    expect(labels).toEqual([
      'Market chart',
      "Charts with an account's trades",
      'Status',
      'Positions',
      'Agents',
      "An agent's card",
      'Suggestions',
      'Recent trades',
    ]);
  });
});
