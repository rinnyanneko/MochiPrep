import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_ACCOUNT_CONFIG, DEFAULT_LIVE_LIMITS, type ExchangePluginList, type ExchangeStatus, type InstalledExchangePlugin, type PendingExchangePlugin } from '@mochiprep/shared';
import { StatusGroups, StatusRow, saveGroup } from '../src/components/ExchangeCard';
import { finishSave, trackOpen } from '../src/lib/dialogSave';
import { GroupedAccountOptions } from '../src/components/trading';
import { api } from '../src/lib/api';
import type { AccountView } from '../src/store';
import {
  ApprovalForm,
  EXCHANGES_DESCRIPTION,
  ExchangesView,
  UpdateForm,
  MissingPluginNotice,
  NOT_AFFILIATED,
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
    const html = renderToStaticMarkup(<ExchangesView list={list} busy={false} onInstall={noop} onUpdate={noop} onRetry={noop} onRemove={noop} />);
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

  it('says who made a plugin, never that a company did', () => {
    const html = renderToStaticMarkup(<ExchangesView list={list} busy={false} onInstall={noop} onUpdate={noop} onRetry={noop} onRemove={noop} />);
    expect(html).toContain('By MochiPrep');
    expect(html).toContain('Third party');
    expect(html).not.toMatch(/official<|Official/);
    for (const name of ['OKX', 'Bybit', 'Binance']) expect(EXCHANGES_DESCRIPTION).toContain(name);
    expect(EXCHANGES_DESCRIPTION).not.toMatch(/official/i);
    for (const name of ['OKX', 'Bybit', 'Binance', 'Discord', 'Telegram']) expect(NOT_AFFILIATED).toContain(name);
  });

  it('offers an update, and a reinstall for a plugin this build cannot run', () => {
    const render = (update?: InstalledExchangePlugin['update']) => renderToStaticMarkup(
      <ExchangesView list={{ ...list, installed: [{ ...list.installed[0]!, update }] }} busy={false} onInstall={noop} onUpdate={noop} onRetry={noop} onRemove={noop} />,
    );
    expect(render({ version: '1.3.0' })).toContain('Update to 1.3.0');
    expect(render({ version: '1.1.0', reinstall: true })).toContain('Install version 1.1.0');
    expect(render()).not.toContain('Update to');
  });

  it('says an update disarms and disconnects before it starts', () => {
    const plugin = { ...list.installed[0]!, update: { version: '1.3.0' } };
    const html = renderToStaticMarkup(<UpdateForm plugin={plugin} busy={false} onUpdate={noop} onCancel={noop} />);
    expect(html).toContain('disarms and disconnects every OKX account');
    expect(html).toContain('Update to 1.3.0');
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

const accountView = (id: string, patch: Partial<AccountView>): AccountView => ({
  id,
  name: id,
  source: 'LIVE',
  venue: 'OKX_LIVE',
  exchangeUid: null,
  liveLimits: null,
  isDemo: false,
  initialBalance: '0',
  walletBalance: '0',
  usedMargin: '0',
  realizedPnl: '0',
  feesPaid: '0',
  fundingPaid: '0',
  config: DEFAULT_ACCOUNT_CONFIG,
  createdAt: 0,
  balance: {} as AccountView['balance'],
  ...patch,
});
const rowStatus = (accountId: string): ExchangeStatus => ({
  accountId,
  name: accountId,
  venue: 'OKX_LIVE',
  connected: true,
  saved: false,
  armed: false,
  healthy: true,
  lastSyncAt: null,
  error: null,
  limits: DEFAULT_LIVE_LIMITS,
  plugin: { state: 'running' },
});

describe('Account groups in the UI', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });
  // The card reads the store, which a static render shows only in its initial state, so the groups are rendered from props.
  const card = (statuses: ExchangeStatus[], accounts: AccountView[]) =>
    renderToStaticMarkup(<StatusGroups statuses={statuses} accounts={accounts} targets={[]} onReconnect={noop} onArm={noop} />);

  it('shows the group title once, above a main account and its sub-account', () => {
    const html = card(
      [rowStatus('sub'), rowStatus('main')],
      [accountView('main', { exchangeUid: '1' }), accountView('sub', { exchangeUid: '2', masterUid: '1' })],
    );
    expect(html.split('OKX · Main account 1')).toHaveLength(2);
    expect(html.indexOf('OKX · Main account 1')).toBeLessThan(html.indexOf('>main<'));
    expect(html.indexOf('>main<')).toBeLessThan(html.indexOf('>sub<'));
    expect(html).toContain('Sub-account of 1');
    expect(html.split('Sub-account of')).toHaveLength(2);
  });

  it('lists a status whose account has not loaded yet last, without a title', () => {
    const html = card([rowStatus('late'), rowStatus('main')], [accountView('main', { exchangeUid: '1' })]);
    expect(html.split('data-testid="account-group"')).toHaveLength(2);
    expect(html.indexOf('>main<')).toBeLessThan(html.indexOf('>late<'));
  });

  it("keeps a dialog marked open through Strict Mode's extra cleanup and setup, and closed after unmount", () => {
    const open = { current: true };
    // Strict Mode on mount: setup, cleanup, setup again.
    trackOpen(open)();
    const cleanup = trackOpen(open);
    expect(open.current).toBe(true);
    cleanup();
    expect(open.current).toBe(false);
  });

  describe('a Save after Strict Mode remounted the dialog', () => {
    // The dialog's flag as Strict Mode leaves it on mount: setup, cleanup, setup again.
    const mounted = () => {
      const open = { current: true };
      trackOpen(open)();
      trackOpen(open);
      return open;
    };

    it('closes the dialog when the server saves an unchanged name', async () => {
      const busy: boolean[] = [];
      const close = vi.fn();
      await finishSave(mounted(), async () => accountView('a', { groupLabel: 'Desk A' }), (b) => busy.push(b), close);
      expect(busy).toEqual([true, false]);
      expect(close).toHaveBeenCalledOnce();
    });

    it('keeps the dialog open and editable after a refusal', async () => {
      const busy: boolean[] = [];
      const close = vi.fn();
      await finishSave(mounted(), async () => undefined, (b) => busy.push(b), close);
      expect(busy).toEqual([true, false]);
      expect(close).not.toHaveBeenCalled();
    });

    it('touches nothing when the dialog closed before the save finished', async () => {
      const open = mounted();
      const busy: boolean[] = [];
      const close = vi.fn();
      await finishSave(open, async () => {
        open.current = false;
        return accountView('a', {});
      }, (b) => busy.push(b), close);
      expect(busy).toEqual([true]);
      expect(close).not.toHaveBeenCalled();
    });
  });

  it('offers a Group button on every account row, disabled until its account loads', () => {
    const groupButton = /<button([^>]*)>(?:(?!<\/button>).)*Group<\/button>/s;
    const loaded = renderToStaticMarkup(<StatusRow status={rowStatus('a')} account={accountView('a', {})} onReconnect={noop} onArm={noop} />);
    expect(loaded.match(groupButton)?.[1]).not.toContain('disabled=""');
    // A row without its account is regrouped when the account arrives, which would drop an open editor.
    const loading = renderToStaticMarkup(<StatusRow status={rowStatus('a')} onReconnect={noop} onArm={noop} />);
    expect(loading.match(groupButton)?.[1]).toContain('disabled=""');
  });

  it('sends the typed group name, and null for an empty field', async () => {
    const put = vi.spyOn(api, 'put').mockResolvedValue({});
    await saveGroup('a1', ' Desk A ');
    await saveGroup('a1', '   ');
    expect(put.mock.calls).toEqual([
      ['/accounts/a1/group', { groupLabel: 'Desk A' }],
      ['/accounts/a1/group', { groupLabel: null }],
    ]);
  });

  it('renders no optgroup for one group, and one per group for several', () => {
    const picker = (accounts: AccountView[]) => renderToStaticMarkup(<select><GroupedAccountOptions accounts={accounts} /></select>);
    expect(picker([accountView('main', { exchangeUid: '1' }), accountView('sub', { exchangeUid: '2', masterUid: '1' })])).not.toContain('<optgroup');
    const html = picker([accountView('a', { exchangeUid: '1' }), accountView('b', { venue: 'OKX_DEMO', exchangeUid: '1' })]);
    expect(html.split('<optgroup')).toHaveLength(3);
    expect(html).toContain('<optgroup label="OKX · UID 1">');
    expect(html).toContain('<optgroup label="OKX demo · UID 1">');
  });
});
