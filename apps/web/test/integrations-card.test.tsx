import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import type { InstalledIntegration, IntegrationList, PendingIntegration } from '@mochiprep/shared';
import { FULL_ACCESS_WARNING, IntegrationApproval, IntegrationsView } from '../src/components/IntegrationsCard';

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
  access: { users: [{ id: '42', label: 'Me', ping: true }], chats: [{ id: '-100', label: 'Alerts' }] },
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
const view = (installed: InstalledIntegration[], locked = false) => {
  const list: IntegrationList = { installed, locked };
  return html(<IntegrationsView list={list} busy={false} open={null} onOpen={noop} onEnable={noop} onRetry={noop} onRemove={noop} onConfigure={done} onAccess={done} />);
};
const approval = (over: Partial<PendingIntegration>, phrase = '') =>
  html(<IntegrationApproval pending={{ ...pending, ...over }} phrase={phrase} busy={false} onPhrase={noop} onApprove={noop} onCancel={noop} />);
const approveButton = (text: string) => /<button[^>]*>(?:(?!<\/button>).)*Approve plugin<\/button>/s.exec(text)![0];

describe('Integrations card', () => {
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
});
