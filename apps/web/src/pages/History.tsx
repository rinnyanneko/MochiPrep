import type { Fill, LedgerEvent, Order, Position } from '@mochiprep/shared';
import { PageTitle } from '@/components/Shell';
import { AccountPicker, ClosedPositionsTable, FillsTable, LedgerTable, OrdersTable, useCurrentAccount } from '@/components/trading';
import { Badge, Card, Tabs } from '@/components/ui';
import { api } from '@/lib/api';
import { t } from '@/lib/i18n';
import { oneOf, useRemembered } from '@/lib/remembered';
import { useApp, useQuery } from '@/store';

const HISTORY_TABS = ['closed', 'orders', 'fills', 'ledger'] as const;

export function HistoryPage() {
  const source = useApp((s) => s.source);
  const account = useCurrentAccount();
  const id = account?.id;
  const exchange = !!account && account.venue !== 'PAPER';
  const [rememberedTab, setTab] = useRemembered<string>('history.tab', 'closed', oneOf<string>(HISTORY_TABS));
  // An exchange account has no local ledger.
  const tab = exchange && rememberedTab === 'ledger' ? 'closed' : rememberedTab;
  const { data: closed } = useQuery(() => (id ? api.get<Position[]>(`/accounts/${id}/closed-positions?limit=500`) : Promise.resolve([])), [id], ['positions']);
  const { data: orders } = useQuery(() => (id ? api.get<Order[]>(`/accounts/${id}/orders?limit=500`) : Promise.resolve([])), [id], ['orders']);
  const { data: fills } = useQuery(() => (id ? api.get<Fill[]>(`/accounts/${id}/fills?limit=500`) : Promise.resolve([])), [id], ['orders']);
  const { data: ledger } = useQuery(() => (id ? api.get<LedgerEvent[]>(`/accounts/${id}/ledger?limit=1000`) : Promise.resolve([])), [id], ['orders', 'positions']);
  const { data: audit } = useQuery(() => (id ? api.get<{ consistent: boolean; issues: string[] }>(`/accounts/${id}/audit`) : Promise.resolve(null)), [id], ['orders', 'positions']);
  return (
    <>
      <PageTitle
        title={t('History')}
        description={source === 'REPLAY' ? t('Closed positions, orders and fills on the replay tape.') : t('Closed positions, orders and fills on live data.')}
        action={
          <div className="flex flex-wrap items-center gap-2">
            {audit && <Badge tone={audit.consistent ? 'up' : 'down'} title={audit.issues.join('\n')} data-testid="ledger-audit">{audit.consistent ? t('Ledger balances match') : t('Ledger mismatch')}</Badge>}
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
          {tab === 'closed' && <ClosedPositionsTable positions={closed ?? []} />}
          {tab === 'orders' && <OrdersTable orders={orders ?? []} exchange={exchange} emptyText={t('No orders yet.')} />}
          {tab === 'fills' && <FillsTable fills={fills ?? []} />}
          {tab === 'ledger' && <LedgerTable events={ledger ?? []} />}
        </Tabs>
      </Card>
    </>
  );
}
