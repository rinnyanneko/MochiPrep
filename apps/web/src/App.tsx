import { lazy, Suspense, useEffect } from 'react';
import { Shell } from './components/Shell';
import { parseRoute, type Page } from './lib/route';
import { useApp } from './store';

// Each page is its own chunk, so opening the interface loads only the page in view; the charting
// library, for one, arrives only with a page that draws a chart.
const PAGES: Record<Page, React.LazyExoticComponent<() => React.ReactNode>> = {
  dashboard: lazy(() => import('./pages/Dashboard').then((m) => ({ default: m.DashboardPage }))),
  trading: lazy(() => import('./pages/Paper').then((m) => ({ default: m.PaperPage }))),
  ai: lazy(() => import('./pages/Ai').then((m) => ({ default: m.AiPage }))),
  history: lazy(() => import('./pages/History').then((m) => ({ default: m.HistoryPage }))),
  settings: lazy(() => import('./pages/Settings').then((m) => ({ default: m.SettingsPage }))),
};

export function App() {
  const page = useApp((s) => s.page);
  // Texts are read while rendering, so a new language or term redraws the whole tree from here.
  // Nothing remounts: what is typed in a form, the focus and the scroll position all stay.
  useApp((s) => s.locale);
  useApp((s) => s.terms);
  useEffect(() => {
    const onHash = () => useApp.setState(parseRoute(location.hash));
    window.addEventListener('hashchange', onHash);
    return () => window.removeEventListener('hashchange', onHash);
  }, []);
  const Current = PAGES[page];
  return (
    <Shell>
      {/* Chunks are local files served by the backend, so the wait is a few milliseconds: no spinner. */}
      <Suspense fallback={null}>
        <Current />
      </Suspense>
    </Shell>
  );
}
