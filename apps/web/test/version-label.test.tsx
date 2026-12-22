import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { Footer } from '../src/components/Shell';
import { api } from '../src/lib/api';
import { DYOR_NOTICE } from '../src/lib/notices';
import { useApp } from '../src/store';

// The store reads the page from the URL when it loads.
vi.hoisted(() => {
  vi.stubGlobal('location', { hash: '' });
});

// A server render reads the store's initial state, not what setState changed after it.
const render = (version: string | null) => {
  Object.assign(useApp.getInitialState(), { version });
  return renderToStaticMarkup(<Footer />);
};
afterEach(() => {
  Object.assign(useApp.getInitialState(), { version: null });
  vi.restoreAllMocks();
});

describe('Version label', () => {
  it('shows the version the backend reports, a Dev one whole, beside the notice', () => {
    const html = render('0.2.2-dev.14');
    expect(html).toContain('>v0.2.2-dev.14</span>');
    expect(html).toContain(DYOR_NOTICE);
  });

  it('shows no label before the backend has answered', () => {
    const html = render(null);
    expect(html).not.toContain('app-version');
    expect(html).toContain(DYOR_NOTICE);
  });

  it('reads the version from the health route', async () => {
    const get = vi.spyOn(api, 'get').mockResolvedValue({ ok: true, version: '0.2.2-dev.14' });
    await useApp.getState().refreshVersion();
    expect(get).toHaveBeenCalledWith('/health');
    expect(useApp.getState().version).toBe('0.2.2-dev.14');
  });

  it('drops the version it knew when the health route cannot be read', async () => {
    useApp.setState({ version: '0.2.2-dev.14' });
    vi.spyOn(api, 'get').mockRejectedValue(new Error('down'));
    await useApp.getState().refreshVersion();
    expect(useApp.getState().version).toBeNull();
  });
});
