import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { DEFAULT_LIVE_LIMITS, type ExchangePluginList, type ExchangeStatus, type PendingExchangePlugin } from '@mochiprep/shared';
import { StatusRow } from '../src/components/ExchangeCard';
import {
  ApprovalForm,
  EXCHANGES_DESCRIPTION,
  ExchangesView,
  MissingPluginNotice,
  RemoveForm,
  THIRD_PARTY_WARNING,
} from '../src/components/ExchangesCard';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

const noop = () => undefined;
const list: ExchangePluginList = {
  installed: [
    { id: 'okx', name: 'OKX', version: '1.2.0', official: true, keyId: 'AAAA111122223333', publisherKey: 'untrusted comment: official', state: 'running' },
    { id: 'acme', name: 'Acme', version: '0.3.1', official: false, keyId: 'BBBB444455556666', publisherKey: 'RWRfullpublisherkeyline', state: 'crashed', problem: 'Stopped 5 times in 10 minutes' },
  ],
  needed: [{ id: 'bybit', name: 'Bybit', problem: 'The catalog could not be reached' }],
  catalog: { available: [{ id: 'okx', name: 'OKX', version: '1.2.0' }], error: 'Offline: no catalog' },
};
const pending: PendingExchangePlugin = {
  token: 'secret-token',
  id: 'acme',
  name: 'Acme',
  version: '0.3.1',
  keyId: 'BBBB444455556666',
  publisherKey: 'RWRfullpublisherkeyline',
  domains: ['api.acme.example'],
};

const approveButton = (html: string) => /<button[^>]*>(?:(?!<\/button>).)*Approve plugin<\/button>/s.exec(html)![0];

describe('Exchanges card', () => {
  it('lists installed plugins with their state, key lines for third parties, and what needs installing', () => {
    const html = renderToStaticMarkup(<ExchangesView list={list} busy={false} onInstall={noop} onRetry={noop} onRemove={noop} />);
    expect(html).toContain('Running');
    expect(html).toContain('Crashed');
    expect(html).toContain('Stopped 5 times in 10 minutes');
    // Third party shows the key id and the whole key; the official one does not.
    expect(html).toContain('BBBB444455556666');
    expect(html).toContain('RWRfullpublisherkeyline');
    expect(html).not.toContain('AAAA111122223333');
    expect(html).toContain('The catalog could not be reached');
    expect(html).toContain('Offline: no catalog');
    expect(html).toContain('Retry');
    expect(html).toContain('Install');
  });

  it('keeps Approve disabled until the phrase matches exactly', () => {
    const render = (phrase: string) =>
      renderToStaticMarkup(<ApprovalForm pending={pending} phrase={phrase} busy={false} onPhrase={noop} onApprove={noop} onCancel={noop} />);
    for (const wrong of ['', 'TRUST', 'trust BBBB444455556666', 'TRUST bbbb444455556666', 'TRUST BBBB444455556666 ', ' TRUST BBBB444455556666']) {
      expect(approveButton(render(wrong)), JSON.stringify(wrong)).toContain('disabled=""');
    }
    expect(approveButton(render('TRUST BBBB444455556666'))).not.toContain('disabled=""');
  });

  it('shows the warning, the key id and the whole key before the phrase input', () => {
    const html = renderToStaticMarkup(<ApprovalForm pending={pending} phrase="" busy={false} onPhrase={noop} onApprove={noop} onCancel={noop} />);
    expect(html.replaceAll('&#x27;', "'")).toContain(THIRD_PARTY_WARNING);
    expect(html.indexOf('This plugin is not made by MochiPrep')).toBeLessThan(html.indexOf('Plugin approval phrase'));
    expect(html).toContain('BBBB444455556666');
    expect(html).toContain('RWRfullpublisherkeyline');
    expect(html).toContain('api.acme.example');
    expect(html).not.toContain('secret-token');
  });

  it('keeps Cancel disabled while the approval is out, so a refused one keeps the upload', () => {
    const render = (busy: boolean) =>
      renderToStaticMarkup(<ApprovalForm pending={pending} phrase="" busy={busy} onPhrase={noop} onApprove={noop} onCancel={noop} />);
    const cancel = (html: string) => /<button[^>]*>Cancel<\/button>/.exec(html)![0];
    expect(cancel(render(true))).toContain('disabled=""');
    expect(cancel(render(false))).not.toContain('disabled=""');
  });

  it('says when saved keys reconnect after a removal, and when the official plugin installs', () => {
    const html = renderToStaticMarkup(
      <RemoveForm plugin={list.installed[0]!} busy={false} onRemove={noop} onCancel={noop} />,
    );
    expect(html).toContain(
      'Saved keys stay: when a plugin is installed again while MochiPrep is unlocked, the accounts with saved keys reconnect at once, with real-money accounts disarmed; while locked, they reconnect at the next unlock.',
    );
    expect(EXCHANGES_DESCRIPTION).toContain('The OKX plugin installs automatically on upgrade when you have OKX accounts; otherwise press Install.');
    expect(EXCHANGES_DESCRIPTION).not.toContain('by itself');
  });

  it('says closing is impossible when the plugin is missing and positions are open', () => {
    const html = renderToStaticMarkup(<MissingPluginNotice name="OKX" hasPositions />).replaceAll('&gt;', '>');
    expect(html).toContain('Needs the OKX plugin. Install it in Settings > Exchanges.');
    expect(html).toContain(
      'Positions on OKX cannot be closed through MochiPrep until the plugin is installed. Stop-loss and take-profit orders already on OKX still work. Close positions on the OKX website if needed.',
    );
    expect(renderToStaticMarkup(<MissingPluginNotice name="OKX" hasPositions={false} />)).not.toContain('cannot be closed');
  });

  it('says on an account row without its plugin that positions cannot be closed, since they cannot be read', () => {
    const status: ExchangeStatus = {
      accountId: 'a1',
      name: 'Main',
      venue: 'OKX_LIVE',
      connected: false,
      saved: true,
      armed: false,
      healthy: false,
      lastSyncAt: null,
      error: null,
      limits: DEFAULT_LIVE_LIMITS,
      plugin: { state: 'missing' },
    };
    const html = renderToStaticMarkup(<StatusRow status={status} onReconnect={noop} onArm={noop} />);
    expect(html).toContain(
      'Positions on OKX cannot be closed through MochiPrep until the plugin is installed. Stop-loss and take-profit orders already on OKX still work. Close positions on the OKX website if needed.',
    );
    expect(html).not.toContain('Reconnect');
    const installed = renderToStaticMarkup(<StatusRow status={{ ...status, plugin: { state: 'running' } }} onReconnect={noop} onArm={noop} />);
    expect(installed).not.toContain('needs-plugin');
  });
});
