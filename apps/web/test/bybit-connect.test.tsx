import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { DEFAULT_LIVE_LIMITS, DEFAULT_RISK_SETTINGS, type ExchangePluginList, type ExchangeStatus } from '@mochiprep/shared';
import { ConnectForm, StatusRow, TRANSFER_WARNING, connectTargets, type ConnectTarget } from '../src/components/ExchangeCard';
import { AgentSettingsFields } from '../src/components/AgentTemplates';
import { activate } from '../src/lib/i18n';
import { VenueBadge } from '../src/components/trading';
import { demoLabel, exchangeIdOf, isLiveVenue, supportsTrailingStop, venueSuffix } from '../src/lib/venue';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const noop = () => undefined;
const bybit: ConnectTarget = {
  id: 'bybit',
  name: 'Bybit',
  connect: {
    environments: ['demo', 'live'],
    credentialFields: [
      { name: 'api_key', label: 'API key', secret: true },
      { name: 'secret_key', label: 'Secret key', secret: true },
    ],
    trailingStop: false,
  },
};
const okx: ConnectTarget = {
  id: 'okx',
  name: 'OKX',
  connect: {
    environments: ['demo', 'live'],
    credentialFields: [
      { name: 'api_key', label: 'API key', secret: true },
      { name: 'secret_key', label: 'Secret key', secret: true },
      { name: 'passphrase', label: 'Passphrase', secret: true },
    ],
    trailingStop: true,
  },
};
const plugins: ExchangePluginList = {
  installed: [
    { id: 'bybit', name: 'Bybit', version: '0.1.1', official: true, keyId: 'K', publisherKey: 'k', state: 'running', connect: bybit.connect },
    { id: 'okx', name: 'OKX', version: '0.1.1', official: true, keyId: 'K', publisherKey: 'k', state: 'running', connect: okx.connect },
  ],
  needed: [],
  catalog: { available: [] },
};
const status = (patch: Partial<ExchangeStatus>): ExchangeStatus => ({
  accountId: 'a1',
  name: 'Main',
  venue: 'BYBIT_LIVE',
  connected: true,
  saved: false,
  armed: false,
  healthy: true,
  lastSyncAt: null,
  error: null,
  limits: DEFAULT_LIVE_LIMITS,
  plugin: { state: 'running' },
  ...patch,
});
const form = (target: ConnectTarget) => renderToStaticMarkup(<ConnectForm target={target} preset={null} onClose={noop} />);

describe('Connect dialog', () => {
  it('renders Bybit\'s two fields from its manifest and no passphrase', () => {
    const html = form(bybit);
    expect(html).toContain('API key');
    expect(html).toContain('Secret key');
    expect(html).not.toContain('Passphrase');
    expect(html).toContain('Use a Unified Trading Account with Isolated Margin and one-way mode. Demo Trading needs a key created in Bybit Demo Trading.');
    expect(html).not.toContain('OKX');
  });

  it('translates the labels of official plugins only', () => {
    activate('ja', { 'API key': 'API キー' });
    const [official] = connectTargets({ ...plugins, installed: [plugins.installed[0]!] });
    const [other] = connectTargets({ ...plugins, installed: [{ ...plugins.installed[0]!, official: false }] });
    expect(form(official!)).toContain('API キー');
    expect(form(other!)).toContain('API key');
    expect(form(other!)).not.toContain('API キー');
    activate('en', {});
  });

  it('keeps OKX\'s texts and its three inputs, whatever its manifest says', () => {
    const html = form(okx);
    expect(html).toContain('Passphrase');
    expect(html).toContain('Try Demo Trading first: it needs a key created in OKX demo mode.');
    expect(html).toContain('The OKX account must use one-way position mode.');
    expect(html).toContain('placeholder="My OKX"');
    expect(html).not.toContain('Bybit');
    // Before the plugin list loads, the dialog is the same.
    expect(form({ id: 'okx', name: 'OKX' })).toBe(html);
  });

  it('offers a Connect button for every installed exchange, OKX first', () => {
    expect(connectTargets(plugins).map((t) => t.id)).toEqual(['okx', 'bybit']);
    expect(connectTargets(null).map((t) => t.id)).toEqual(['okx']);
    const invalid = { ...plugins, installed: [{ ...plugins.installed[0]!, state: 'invalid' as const }, plugins.installed[1]!] };
    expect(connectTargets(invalid).map((t) => t.id)).toEqual(['okx']);
  });
});

describe('Bybit rows and badges', () => {
  it('shows the transfer warning on a connected row, and not otherwise', () => {
    const html = renderToStaticMarkup(<StatusRow status={status({ canTransfer: true })} onReconnect={noop} onArm={noop} />);
    expect(html).toContain(TRANSFER_WARNING);
    expect(html).toContain('This key can transfer funds out of this account.');
    for (const none of [status({}), status({ canTransfer: false }), status({ canTransfer: true, connected: false })]) {
      expect(renderToStaticMarkup(<StatusRow status={none} onReconnect={noop} onArm={noop} />)).not.toContain('transfer funds');
    }
  });

  it('offers Arm on a live Bybit row as on OKX', () => {
    const html = renderToStaticMarkup(<StatusRow status={status({})} onReconnect={noop} onArm={noop} />);
    expect(html).toContain('Arm');
    expect(html).toContain('Disarmed');
  });

  it('badges Bybit Demo, Bybit and OKX\'s as before', () => {
    const badge = (venue: Parameters<typeof VenueBadge>[0]['venue']) => renderToStaticMarkup(<VenueBadge venue={venue} />);
    expect(badge('BYBIT_DEMO')).toContain('Bybit Demo');
    expect(badge('BYBIT_LIVE')).toContain('>Bybit<');
    expect(badge('OKX_LIVE')).toContain('Real money');
    expect(badge('OKX_DEMO')).toContain('OKX demo');
    expect(badge('PAPER')).toContain('Paper');
  });
});

describe('venue helpers', () => {
  it('treats every live venue as real money', () => {
    expect(['OKX_LIVE', 'BYBIT_LIVE'].every((v) => isLiveVenue(v as 'OKX_LIVE'))).toBe(true);
    expect(['PAPER', 'OKX_DEMO', 'BYBIT_DEMO'].some((v) => isLiveVenue(v as 'PAPER'))).toBe(false);
    expect(isLiveVenue(undefined)).toBe(false);
    expect(exchangeIdOf('BYBIT_DEMO')).toBe('bybit');
    expect(exchangeIdOf('PAPER')).toBeNull();
    expect(demoLabel('BYBIT_DEMO')).toBe('Bybit Demo');
    expect(venueSuffix('BYBIT_LIVE')).toBe(' (REAL MONEY)');
    expect(venueSuffix('OKX_DEMO')).toBe(' (OKX demo)');
  });

  it('hides the trailing control for an exchange whose manifest says it cannot trail', () => {
    expect(supportsTrailingStop('BYBIT_LIVE', plugins)).toBe(false);
    expect(supportsTrailingStop('BYBIT_DEMO', plugins)).toBe(false);
    expect(supportsTrailingStop('OKX_LIVE', plugins)).toBe(true);
    expect(supportsTrailingStop('PAPER', plugins)).toBe(true);
    // Before the list loads, only OKX is assumed to trail.
    expect(supportsTrailingStop('OKX_LIVE', null)).toBe(true);
    expect(supportsTrailingStop('BYBIT_LIVE', null)).toBe(false);
  });
});

describe('Agent settings on a Bybit account', () => {
  const value = { risk: DEFAULT_RISK_SETTINGS, allowTrailingStop: false } as Parameters<typeof AgentSettingsFields>[0]['value'];
  it('leaves both trailing controls out when the exchange cannot trail, and keeps them otherwise', () => {
    const off = renderToStaticMarkup(<AgentSettingsFields value={value} onChange={noop} trailing={false} />);
    expect(off).not.toContain('Allow trailing stops');
    expect(off).not.toContain('Trail instead of take profit');
    const on = renderToStaticMarkup(<AgentSettingsFields value={value} onChange={noop} />);
    expect(on).toContain('Allow trailing stops');
    expect(on).toContain('Trail instead of take profit');
  });
});
