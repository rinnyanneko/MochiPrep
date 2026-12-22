import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { activate, loadCatalog } from '../src/lib/i18n';
import { notificationWording } from '../src/lib/notification-wording';
import { activateTerms, DEFAULT_TERMS } from '../src/lib/terms';

const put = vi.hoisted(() => vi.fn<(path: string, body: unknown) => Promise<void>>());
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
  vi.stubGlobal('document', { documentElement: { dataset: {}, style: { setProperty() {} } } });
});
vi.mock('../src/lib/api', () => ({ api: { put }, forgetToken() {}, getToken: () => null }));

import { restoreLanguage, useApp } from '../src/store';

beforeEach(() => {
  put.mockReset().mockResolvedValue(undefined);
});
afterEach(() => {
  activate('en', {});
  activateTerms(DEFAULT_TERMS);
});

describe('notification wording', () => {
  it('says what the interface says', async () => {
    expect(notificationWording({ preset: 'green-red' })).toEqual({
      locale: 'en', long: 'LONG', short: 'SHORT',
      openLong: 'OPEN LONG', openShort: 'OPEN SHORT', closeLong: 'CLOSE LONG', closeShort: 'CLOSE SHORT',
      rise: '#6fd6ae', fall: '#f58a9e',
    });
    activate('zh-Hant', await loadCatalog('zh-Hant'));
    activateTerms({ ...DEFAULT_TERMS, direction: { preset: 'local-long-short' } });
    expect(notificationWording({ preset: 'custom', rise: '#112233', fall: '#445566' })).toMatchObject({
      locale: 'zh-Hant', openLong: '開多', openShort: '開空', closeLong: '平多', closeShort: '平空', rise: '#112233', fall: '#445566',
    });
  });

  it('waits for the remembered language, and then only fills in for none', async () => {
    vi.stubGlobal('navigator', { languages: ['zh-TW'] });
    const restored = restoreLanguage();
    expect(put).not.toHaveBeenCalled();
    await restored;
    await vi.waitFor(() => expect(put).toHaveBeenCalledTimes(1));
    expect(put.mock.calls[0]![1]).toMatchObject({ onlyIfUnset: true, wording: { locale: 'zh-Hant', openLong: '開倉 LONG' } });
  });

  it('is sent again after each choice, in order, and one that failed still counts as a choice', async () => {
    put.mockRejectedValueOnce(new Error('offline'));
    const app = useApp.getState();
    app.setTerms({ ...DEFAULT_TERMS, direction: { preset: 'custom', long: 'UP', short: 'DOWN' } });
    app.setDirectionColors({ preset: 'red-green' });
    await app.setLocale('ja');
    await vi.waitFor(() => expect(put).toHaveBeenCalledTimes(3));
    const last = put.mock.calls.at(-1)!;
    expect(last[0]).toBe('/settings/notifications/wording');
    expect(last[1]).toMatchObject({ onlyIfUnset: false, wording: { locale: 'ja', long: 'UP', rise: '#f58a9e' } });
  });
});
