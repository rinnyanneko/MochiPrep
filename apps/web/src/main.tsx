import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './index.css';
import { App } from './App';
import { restoreLanguage, useApp } from './store';

useApp.getState().connect();
// Whatever goes wrong with a language, the interface still opens, in English.
void restoreLanguage().catch(() => undefined).then(() =>
  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      <App />
    </StrictMode>,
  ),
);
