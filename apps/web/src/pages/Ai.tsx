import { Suspense } from 'react';
import { Tabs } from '@/components/ui';
import { t } from '@/lib/i18n';
import { lazyPage } from '@/lib/load-page';
import { useApp } from '@/store';
import { AgentsPage } from './Agents';
import { DecisionsPage } from './Decisions';

// Only the arena draws a chart, so the charting library waits for it.
const ArenaPage = lazyPage('arena', () => import('./Arena').then((m) => ({ default: m.ArenaPage })));

export function AiPage() {
  const tab = useApp((s) => s.tab);
  const setPage = useApp((s) => s.setPage);
  return (
    <Tabs
      page
      value={tab ?? 'agents'}
      onChange={(next) => setPage('ai', next)}
      tabs={[{ id: 'agents', label: t('Agents') }, { id: 'decisions', label: t('Decisions') }, { id: 'arena', label: t('Arena') }]}
    >
      {tab === 'decisions' ? <DecisionsPage /> : tab === 'arena' ? <Suspense fallback={null}><ArenaPage /></Suspense> : <AgentsPage />}
    </Tabs>
  );
}
