import { lazy, type ReactNode } from 'react';

const RELOADED = 'mochiprep.reloaded.';

/** Whether a reload can help and was not just tried: only once in a row for each page, so it can never loop. */
async function mayReload(marker: string, address: string): Promise<boolean> {
  try {
    if (sessionStorage.getItem(marker)) return false;
    // While the backend is away, a reload would swap the interface for the browser's error page.
    // One that accepts but never answers must not hold the error back, so the wait has an end.
    if (!(await fetch('/', { cache: 'no-store', signal: AbortSignal.timeout(3000) })).ok) return false;
    // The user went on to another page meanwhile: a reload would drop what they do there.
    if (location.hash !== address) return false;
    sessionStorage.setItem(marker, '1');
    return true;
  } catch {
    return false;
  }
}

async function loadPage<T>(name: string, load: () => Promise<T>): Promise<T> {
  // Of its own: a page that loads around a part that does not must not clear the part's marker.
  const marker = RELOADED + name;
  const address = location.hash;
  try {
    const page = await load();
    try {
      sessionStorage.removeItem(marker);
    } catch {
      /* Without storage no reload was made either. */
    }
    return page;
  } catch (error) {
    if (!(await mayReload(marker, address))) throw error;
    location.reload();
    // Nothing to show: the reload replaces this page.
    return new Promise<never>(() => undefined);
  }
}

/**
 * `lazy` for a page in a file of its own. An update restarts the backend under an interface that
 * stays open, and the new build has other file names, so a page not opened before is gone. A
 * reload gets the new build, and the address still names the page. `name` is unique to the page.
 */
export const lazyPage = (name: string, load: () => Promise<{ default: () => ReactNode }>) => lazy(() => loadPage(name, load));
