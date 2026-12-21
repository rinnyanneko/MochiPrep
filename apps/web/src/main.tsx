import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './index.css';
import { App } from './App';
import { ErrorBoundary } from './components/ErrorBoundary';
import { restoreLanguage, useApp } from './store';

useApp.getState().connect();
// Whatever goes wrong with a language, the interface still opens, in English.
void restoreLanguage().catch(() => undefined).then(() =>
  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      {/* For the frame around the pages; a page has a boundary of its own in `App`. */}
      <ErrorBoundary>
        <App />
      </ErrorBoundary>
    </StrictMode>,
  ),
);
