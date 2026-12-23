import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import type { InstalledIntegration, IntegrationList, PendingIntegration, PluginCatalog } from '@mochiprep/shared';
import { BuiltInView, FULL_ACCESS_WARNING, IntegrationApproval, IntegrationsView, withInstalled, type BuiltIn } from '../src/components/IntegrationsCard';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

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
    { name: 'token', label: 'Bot token', secret: true },
    { name: 'room', label: 'Room', secret: false },
  ],
  translations: {},
  configured: ['token'],
  values: {},
  access: { users: [{ id: '42', label: 'Me', ping: true }], chats: [{ id: '-100', label: 'Alerts' }], open: ['chart'] },
  destinations: [],
  state: 'running',
};
const pending: PendingIntegration = {
  token: 'secret-token',
  id: 'acme',
  name: 'Acme Chat',
  version: '0.3.1',
  official: false,
  keyId: 'BBBB444455556666',
  publisherKey: 'RWRfullpublisherkeyline',
  domains: ['api.acme.example'],
  scopes: ['notify'],
  newScopes: ['notify'],
};

const html = (node: React.ReactElement) => renderToStaticMarkup(node).replaceAll('&#x27;', "'").replaceAll('&gt;', '>');
const view = (installed: InstalledIntegration[], locked = false, catalog: PluginCatalog | null = null) => {
  const list: IntegrationList = { installed, locked };
  return html(<IntegrationsView list={list} catalog={catalog} onInstall={noop} busy={false} open={null} onOpen={noop} onEnable={noop} onRetry={noop} onRemove={noop} onConfigure={done} onAccess={done} />);
};
const approval = (over: Partial<PendingIntegration>, phrase = '') =>
  html(<IntegrationApproval pending={{ ...pending, ...over }} phrase={phrase} busy={false} onPhrase={noop} onApprove={noop} onCancel={noop} />);
const approveButton = (text: string) => /<button[^>]*>(?:(?!<\/button>).)*Approve plugin<\/button>/s.exec(text)![0];

describe('Integrations card', () => {
  it('shows an answered change without reading the list again', () => {
    const other = { ...plugin, id: 'other' };
    const saved = { ...plugin, values: { room: 'lobby' } };
    expect(withInstalled({ installed: [other, plugin], locked: false }, saved)).toEqual({ installed: [other, saved], locked: false });
    // Removed meanwhile: an answer does not bring it back.
    expect(withInstalled({ installed: [other], locked: false }, saved)).toEqual({ installed: [other], locked: false });
  });

  it('says the plugin has full local access before approval', () => {
    for (const official of [true, false]) {
      const text = approval({ official });
      expect(text).toContain(FULL_ACCESS_WARNING);
      expect(text.indexOf(FULL_ACCESS_WARNING)).toBeLessThan(text.indexOf('Approve plugin'));
      expect(text).toContain('Send your notifications');
      expect(text).toContain('api.acme.example');
      expect(text).not.toContain('secret-token');
    }
    expect(FULL_ACCESS_WARNING).toBe(
      'This plugin runs as you, with no sandbox. It can read everything MochiPrep stores on this computer, including keys not sealed by a master password.',
    );
  });

  it('needs the exact phrase for a third-party plugin, and none for an official one', () => {
    for (const wrong of ['', 'trust BBBB444455556666', 'TRUST BBBB444455556666 ']) {
      expect(approveButton(approval({}, wrong)), JSON.stringify(wrong)).toContain('disabled=""');
    }
    expect(approveButton(approval({}, 'TRUST BBBB444455556666'))).not.toContain('disabled=""');
    expect(approval({})).toContain('RWRfullpublisherkeyline');
    const official = approval({ official: true });
    expect(approveButton(official)).not.toContain('disabled=""');
    expect(official).not.toContain('Plugin approval phrase');
  });

  it('marks permissions an update adds', () => {
    expect(approval({ newScopes: ['notify'] })).toContain('New');
    expect(approval({ newScopes: [] })).not.toContain('New');
    // One this version of the page does not know is shown by its name rather than hidden.
    expect(approval({ scopes: ['trade'], newScopes: ['trade'] })).toContain('trade');
  });

  it('says in words what each permission allows', () => {
    const scopes = ['notify', 'read', 'act', 'act_confirmed', 'instruct', 'settings'];
    const text = approval({ scopes, newScopes: [] });
    for (const scope of scopes) expect(text, scope).not.toContain(`<li>${scope} `);
    expect(text).toContain('Start agents, close positions and execute suggestions');
  });

  it('warns that a plugin which can trade could confirm for itself', () => {
    const warning = 'so it could confirm one itself';
    for (const scope of ['act_confirmed', 'instruct', 'settings']) expect(approval({ scopes: [scope] }), scope).toContain(warning);
    expect(approval({ scopes: ['notify', 'read', 'act'] })).not.toContain(warning);
  });

  it('lists each plugin with what is wrong with it', () => {
    const text = view([{ ...plugin, connection: { state: 'refused', reason: 'No such bot' } }]);
    expect(text).toContain('Refused');
    expect(text).toContain('No such bot');
    expect(text).toContain('aria-label="Settings for Acme Chat"');
    expect(view([{ ...plugin, state: 'crashed', problem: 'It kept stopping' }])).toContain('It kept stopping');
    expect(view([{ ...plugin, state: 'locked', configured: [] }], true)).toContain('Locked');
    expect(view([{ ...plugin, state: 'needs_config', configured: [] }])).toContain('Fill in its settings to start it.');
    expect(view([])).toContain('No integration plugins are installed.');
  });

  it('lists what is built in like a plugin, and opens its page in place of the list', () => {
    const items: BuiltIn[] = [{ id: 'builtin:webhook', name: 'Discord webhook', state: { text: 'Set up', tone: 'up' }, page: <p>its own page</p> }];
    const rows = (open: string | null) => html(<BuiltInView items={items} open={open} hidden={open !== null} onOpen={noop} />);
    expect(rows(null)).toContain('Built in');
    expect(rows(null)).toContain('Set up');
    expect(rows(null)).toContain('aria-label="Settings for Discord webhook"');
    expect(rows(null)).toMatch(/<div hidden=""[^>]*data-testid="built-in-page"/);
    expect(rows('builtin:webhook')).toMatch(/<div hidden=""[^>]*data-testid="built-in"/);
    expect(rows('builtin:webhook')).not.toMatch(/<div hidden=""[^>]*data-testid="built-in-page"/);
  });

  const discord = { id: 'discord', name: 'Discord', version: '0.3.0' };

  it('says who made a plugin, never that a company did', () => {
    const ours = view([{ ...plugin, id: 'discord', name: 'Discord', official: true }], false, { available: [{ ...discord, id: 'telegram', name: 'Telegram' }] });
    expect(ours.match(/By MochiPrep/g)).toHaveLength(3);
    expect(ours).not.toContain('Official');
    expect(view([plugin])).toContain('Third party');
    expect(approval({ official: true })).toContain('By MochiPrep');
  });

  it('offers an official integration that is not installed', () => {
    const text = view([plugin], false, { available: [discord] });
    expect(text).toContain('aria-label="Install Discord"');
    expect(text).toContain('0.3.0');
    expect(view([], false, { available: [discord] })).not.toContain('No integration plugins are installed.');
    expect(view([{ ...plugin, id: 'discord' }], false, { available: [discord] })).not.toContain('Install Discord');
  });

  it('offers an update only to an official plugin of another version', () => {
    const installed = { ...plugin, id: 'discord', name: 'Discord', official: true };
    const offer = (over: Partial<InstalledIntegration>) => view([{ ...installed, ...over }], false, { available: [discord] });
    expect(offer({})).toContain('Update to 0.3.0');
    expect(offer({ version: '0.3.0' })).not.toContain('Update to');
    expect(offer({ official: false })).not.toContain('Update to');
    expect(view([installed])).not.toContain('Update to');
  });

  it('shows why the catalog could not be read, and still what is installed', () => {
    const text = view([plugin], false, { available: [], error: 'Could not download the plugin catalog' });
    expect(text).toContain('Could not download the plugin catalog');
    expect(text).toContain('Acme Chat');
  });
});
