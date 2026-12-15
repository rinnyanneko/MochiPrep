import { useState } from 'react';
import type { DecisionOutcome, DecisionRecord } from '@mochiprep/shared';
import { PageTitle } from '@/components/Shell';
import { DecisionDetail, DecisionList, OUTCOME_OPTIONS } from '@/components/trading';
import { Card, CardHeader, Select } from '@/components/ui';
import { api } from '@/lib/api';
import { t } from '@/lib/i18n';
import { oneOf, useRemembered } from '@/lib/remembered';
import { useApp, useQuery, useSourceAccounts } from '@/store';

/** Every decision of the source in view, newest first, with its details. */
export function DecisionsPage() {
  const source = useApp((s) => s.source);
  const accounts = useSourceAccounts();
  const ids = new Set(accounts.map((a) => a.id));
  const [outcome, setOutcome] = useRemembered<DecisionOutcome | ''>('history.outcome', '', oneOf(['', ...OUTCOME_OPTIONS.map((o) => o.value)]));
  const [selected, setSelected] = useState(() => useApp.getState().decisionId);
  const { data } = useQuery(() => api.get<DecisionRecord[]>('/decisions?limit=1000'), [], ['decisions']);
  const matching = (data ?? []).filter((d) => ids.has(d.accountId) && (!outcome || d.outcome === outcome));
  const decisions = matching.slice(0, 300);
  const current = matching.find((d) => d.id === selected) ?? matching[0];
  return (
    <>
    <PageTitle title={t('Decisions')} description={source === 'REPLAY' ? t('Every decision on the replay tape.') : t('Every decision on live data.')} />
    <div className="grid gap-3 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
      <Card className="flex max-h-[760px] flex-col">
        <CardHeader
          title={t('AI decisions')}
          description={t('{count} shown, newest first', { count: decisions.length })}
          action={
            <Select aria-label={t('Filter by outcome')} className="w-44" value={outcome} onChange={(e) => setOutcome(e.target.value as DecisionOutcome | '')}>
              <option value="">{t('All outcomes')}</option>
              {OUTCOME_OPTIONS.map((o) => <option key={o.value} value={o.value}>{t(o.label)}</option>)}
            </Select>
          }
        />
        <div className="min-h-0 flex-1 overflow-y-auto">
          <DecisionList decisions={decisions} selected={current?.id} onSelect={(d) => setSelected(d.id)} emptyText={t('No decisions match.')} />
        </div>
      </Card>
      <Card className="max-h-[760px] overflow-y-auto">
        <CardHeader title={t('Decision detail')} />
        {current ? <DecisionDetail decision={current} /> : <p className="px-5 pb-6 text-[13px] text-ink-3">{t('Nothing selected.')}</p>}
      </Card>
    </div>
    </>
  );
}
