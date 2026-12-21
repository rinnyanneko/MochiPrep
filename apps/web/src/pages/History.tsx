import type { ReactNode } from 'react';
import type { ExchangeClosedPosition, Fill, LedgerEvent, Order, Position, Topic } from '@mochiprep/shared';
import { PageTitle } from '@/components/Shell';
import { AccountPicker, ClosedPositionsTable, FillsTable, LedgerTable, OrdersTable, useCurrentAccount } from '@/components/trading';
import { Badge, Card, Tabs } from '@/components/ui';
import { api } from '@/lib/api';
import { t } from '@/lib/i18n';
import { useApp, usePageTab, useQuery } from '@/store';

/**
 * One list of an account's records. Keyed by the account where it is used: a query keeps its last
 * answer until the next one, and one account's rows must never stand under another's name.
 */
function Records<T>({ id, path, topics, children }: Readonly<{ id: string | undefined; path: string; topics: Topic[]; children(rows: T[]): ReactNode }>) {
  const { data, error } = useQuery(() => (id ? api.get<T[]>(`/accounts/${id}/${path}`) : Promise.resolve([])), [id, path], topics);
  return (
    <>
      {error && <p role="alert" className="px-5 py-3 text-[13px] text-down">{error}</p>}
      {data ? children(data) : !error && <p role="status" className="px-5 py-8 text-center text-[13px] text-ink-3">{t('Loading…')}</p>}
    </>
  );
}

function AuditBadge({ id }: Readonly<{ id: string }>) {
  const { data: audit } = useQuery(() => api.get<{ consistent: boolean; issues: string[] }>(`/accounts/${id}/audit`), [id], ['orders', 'positions']);
  if (!audit) return null;
  return <Badge tone={audit.consistent ? 'up' : 'down'} title={audit.issues.join('\n')} data-testid="ledger-audit">{audit.consistent ? t('Ledger balances match') : t('Ledger mismatch')}</Badge>;
}

export function HistoryPage() {
  const source = useApp((s) => s.source);
  const account = useCurrentAccount();
  const id = account?.id;
  const exchange = !!account && account.venue !== 'PAPER';
  const [tabInView, setTab] = usePageTab('history', 'closed');
  // An exchange account has no local ledger.
  const tab = exchange && tabInView === 'ledger' ? 'closed' : tabInView;
  return (
    <>
      <PageTitle
        title={t('History')}
        description={source === 'REPLAY' ? t('Closed positions, orders and fills on the replay tape.') : t('Closed positions, orders and fills on live data.')}
        action={
          <div className="flex flex-wrap items-center gap-2">
            {id && <AuditBadge key={id} id={id} />}
            <AccountPicker />
          </div>
        }
      />
      <Card>
        <Tabs
          value={tab}
          onChange={setTab}
          tabs={[
            { id: 'closed', label: t('Closed positions') },
            { id: 'orders', label: t('Order history') },
            { id: 'fills', label: t('Fills') },
            ...(exchange ? [] : [{ id: 'ledger', label: t('Ledger') }]),
          ]}
        >
          {tab === 'closed' && <Records<Position | ExchangeClosedPosition> key={id} id={id} path="closed-positions?limit=500" topics={['positions']}>{(rows) => <ClosedPositionsTable positions={rows} venue={account?.venue} />}</Records>}
          {tab === 'orders' && <Records<Order> key={id} id={id} path="orders?limit=500" topics={['orders']}>{(rows) => <OrdersTable orders={rows} exchange={exchange} emptyText={t('No orders yet.')} />}</Records>}
          {tab === 'fills' && <Records<Fill> key={id} id={id} path="fills?limit=500" topics={['orders']}>{(rows) => <FillsTable fills={rows} />}</Records>}
          {tab === 'ledger' && <Records<LedgerEvent> key={id} id={id} path="ledger?limit=1000" topics={['orders', 'positions']}>{(rows) => <LedgerTable events={rows} />}</Records>}
        </Tabs>
      </Card>
    </>
  );
}
