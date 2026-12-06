import { CircleCheck, CircleX, Pencil, Trash2 } from 'lucide-react';
import { useState } from 'react';
import type {
  AccountVenue,
  DecisionOutcome,
  DecisionRecord,
  ExchangePluginList,
  Fill,
  LedgerEvent,
  Order,
  OrderResult,
  PaperAccount,
  Position,
  PositionView,
  Protection,
  TrailingStopSpec,
} from '@mochiprep/shared';
import { groupAccounts } from '@/lib/accountGroups';
import { api } from '@/lib/api';
import { money, pct, pnlClass, price, qty, shortId, signedMoney } from '@/lib/format';
import { externalBadgeLabel, trailingText } from '@/lib/protection';
import { demoLabel, exchangeIdOf, exchangeName, supportsTrailingSpread, supportsTrailingStop, venueSuffix } from '@/lib/venue';
import { cn } from '@/lib/utils';
import { attempt, useApp, useDateTime, usePriceTicks, useQuery, useSourceAccounts } from '@/store';
import { Badge, Button, Dialog, Field, Input, Segmented, Select, Table, type Tone } from './ui';

export function AccountPicker({ allowAll, className }: { allowAll?: boolean; className?: string }) {
  const accounts = useSourceAccounts();
  const accountId = useApp((s) => s.accountId);
  const setAccountId = useApp((s) => s.setAccountId);
  const value = accountId && accounts.some((a) => a.id === accountId) ? accountId : allowAll ? '' : (accounts[0]?.id ?? '');
  return (
    <Select aria-label="Paper account" className={cn('w-56', className)} value={value} onChange={(e) => setAccountId(e.target.value || null)}>
      {allowAll && <option value="">All accounts</option>}
      {accounts.length === 0 && !allowAll && <option value="">No accounts yet</option>}
      <GroupedAccountOptions accounts={accounts} />
    </Select>
  );
}

/** The accounts as options, under one `optgroup` per group only when there is more than one. */
export function GroupedAccountOptions({ accounts }: Readonly<{ accounts: PaperAccount[] }>) {
  const groups = groupAccounts(accounts);
  const options = (list: PaperAccount[]) => list.map((a) => <option key={a.id} value={a.id}>{a.name}{venueSuffix(a.venue)}</option>);
  if (groups.length <= 1) return <>{options(groups[0]?.accounts ?? [])}</>;
  return <>{groups.map((g) => <optgroup key={g.key} label={g.title}>{options(g.accounts)}</optgroup>)}</>;
}

/** OKX's live badge keeps its text; another exchange's are named for it, with the live one in the real-money colour. */
export function VenueBadge({ venue }: { venue: AccountVenue }) {
  if (venue === 'OKX_LIVE') return <Badge tone="down">Real money</Badge>;
  if (venue === 'BYBIT_LIVE') return <Badge tone="down">Bybit</Badge>;
  if (venue === 'BINANCE_LIVE') return <Badge tone="down">Binance</Badge>;
  if (venue === 'PAPER') return <Badge>Paper</Badge>;
  return <Badge tone="info">{demoLabel(venue)}</Badge>;
}

/** The account in view: the picked one if it belongs to this source, else the first. */
export function useCurrentAccount() {
  const accounts = useSourceAccounts();
  const accountId = useApp((s) => s.accountId);
  return accounts.find((a) => a.id === accountId) ?? accounts[0];
}

export const sideBadge = (side: Position['side']) => <Badge tone={side === 'LONG' ? 'rise' : 'fall'}>{side}</Badge>;
const orderSide = (side: Order['side']) => <span className={side === 'BUY' ? 'text-rise' : 'text-fall'}>{side}</span>;

/** Moves the decimal point of a plain decimal string, so a percent and a ratio convert without float math. */
function shiftPoint(value: string, places: number): string {
  const [int = '', frac = ''] = value.trim().split('.');
  let digits = int + frac;
  let point = int.length + places;
  if (point <= 0) {
    digits = '0'.repeat(1 - point) + digits;
    point = 1;
  } else if (point > digits.length) {
    digits += '0'.repeat(point - digits.length);
  }
  const whole = digits.slice(0, point).replace(/^0+(?=\d)/, '') || '0';
  const rest = trimTrailingZeros(digits.slice(point));
  return rest ? `${whole}.${rest}` : whole;
}

/** A scan, not `/0+$/`: that regex retries from every zero of a long run and goes quadratic. */
function trimTrailingZeros(s: string): string {
  let end = s.length;
  while (end > 0 && s[end - 1] === '0') end--;
  return s.slice(0, end);
}
const isDecimal = (v: string) => /^\d+(\.\d+)?$/.test(v.trim());

type TrailKind = TrailingStopSpec['kind'] | 'NONE';

/** The trailing kinds the dialog offers: Price (a spread) only where the exchange can trail by one. */
export function trailKindOptions(canSpread: boolean): { value: TrailKind; label: string }[] {
  const options: { value: TrailKind; label: string }[] = [{ value: 'NONE', label: 'None' }, { value: 'RATIO', label: 'Percent' }];
  return canSpread ? [...options, { value: 'SPREAD', label: 'Price' }] : options;
}

function ProtectionDialog({ position, onClose }: { position: PositionView; onClose(): void }) {
  const [stop, setStop] = useState(position.stopLoss ?? '');
  const [target, setTarget] = useState(position.takeProfit ?? '');
  const [targetEdited, setTargetEdited] = useState(false);
  const current = position.trailingStop;
  const [kind, setKind] = useState<TrailKind>(current?.kind ?? 'NONE');
  const [trailEdited, setTrailEdited] = useState(false);
  // A ratio is shown as a percent: 0.01 reads 1.
  const [callback, setCallback] = useState(current ? (current.kind === 'RATIO' ? shiftPoint(current.callback, 2) : current.callback) : '');
  const [activation, setActivation] = useState(current?.activationPrice ?? '');
  const [saving, setSaving] = useState(false);
  const toast = useApp((s) => s.toast);
  const tickOf = usePriceTicks();
  const venue = useApp((s) => s.accounts.find((a) => a.id === position.accountId)?.venue ?? 'PAPER');
  const { data: plugins } = useQuery(() => api.get<ExchangePluginList>('/exchange-plugins'), [], ['exchange']);
  // The core refuses a trailing stop on an exchange whose plugin cannot hold one, so it is not offered.
  const canTrail = supportsTrailingStop(venue, plugins);
  // Nor a price spread where the exchange trails by a ratio only (Binance).
  const canSpread = supportsTrailingSpread(venue, plugins);
  const save = async () => {
    if (kind !== 'NONE' && !isDecimal(callback)) return toast('error', 'Enter the callback as a positive number');
    const trailingStop: TrailingStopSpec | null =
      kind === 'NONE' ? null : { kind, callback: kind === 'RATIO' ? shiftPoint(callback, -2) : callback.trim(), activationPrice: activation.trim() || null };
    setSaving(true);
    const result = await attempt(() =>
      api.put<{ pending: boolean }>(`/positions/${position.accountId}/${position.symbol}/protection`, {
        stopLoss: stop.trim() || null,
        takeProfit: target.trim() || null,
        keepTakeProfit: !targetEdited,
        ...(trailEdited ? { trailingStop } : {}),
      }),
    );
    setSaving(false);
    if (!result) return;
    // On OKX an unanswered placement is resolved later; the dialog must not claim it is in force.
    if (result.pending) {
      const name = exchangeName(exchangeIdOf(venue) ?? 'okx');
      toast('warn', `Sent to ${name}, awaiting confirmation. The old protection stays until ${name} confirms.`);
    }
    onClose();
  };
  return (
    <Dialog open onOpenChange={onClose} title={`Protection for ${position.symbol}`} description={`${position.side} ${qty(position.quantity)} from ${price(position.entryPrice, position.symbol, tickOf(position.accountId, position.symbol))}. Leave a field empty to remove it.`}>
      <div className="grid grid-cols-2 gap-3">
        <Field label="Stop loss"><Input inputMode="decimal" value={stop} onChange={(e) => setStop(e.target.value)} /></Field>
        <Field label="Take profit"><Input inputMode="decimal" value={target} onChange={(e) => { setTarget(e.target.value); setTargetEdited(true); }} /></Field>
      </div>
      <div className="mt-4 space-y-3">
        {canTrail && <div className="flex items-center justify-between gap-3">
          <span className="text-xs font-semibold text-ink-2">Trailing stop</span>
          <Segmented<TrailKind>
            label="Trailing stop kind"
            value={kind}
            onChange={(value) => { setKind(value); setTrailEdited(true); }}
            options={trailKindOptions(canSpread)}
          />
        </div>}
        {canTrail && kind !== 'NONE' && (
          <div className="grid grid-cols-2 gap-3">
            <Field label={kind === 'RATIO' ? 'Callback (%)' : 'Callback (USDT)'}>
              <Input aria-label="Trailing callback" inputMode="decimal" value={callback} onChange={(e) => { setCallback(e.target.value); setTrailEdited(true); }} />
            </Field>
            <Field label="Activation price" hint="Optional">
              <Input aria-label="Trailing activation price" inputMode="decimal" value={activation} onChange={(e) => { setActivation(e.target.value); setTrailEdited(true); }} />
            </Field>
          </div>
        )}
        {position.externalProtection.length > 0 && (
          <p className="text-xs text-ink-3">Orders marked External were placed on {exchangeName(exchangeIdOf(venue) ?? 'okx')} itself, and MochiPrep never changes them. Cancel pending marks an old MochiPrep order that {exchangeName(exchangeIdOf(venue) ?? 'okx')} has not yet confirmed cancelled; MochiPrep keeps retrying it.</p>
        )}
      </div>
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onClose}>Cancel</Button>
        <Button variant="primary" onClick={save} disabled={saving}>Save</Button>
      </div>
    </Dialog>
  );
}

/** Trailing trigger and the owner's own OKX-app orders, under the fixed stop and target. */
function ProtectionExtras({ p, tick }: { p: PositionView; tick: string | undefined }) {
  const trail = p.trailingStop;
  if (!trail && p.externalProtection.length === 0) return null;
  return (
    <div className="mt-0.5 flex flex-wrap justify-end gap-1 text-[11px]">
      {trail && (
        <Badge tone="info" data-testid="trailing-trigger">
          Trail {trail.triggerPrice ? price(trail.triggerPrice, p.symbol, tick) : trailingText(trail)}
        </Badge>
      )}
      {p.externalProtection.map((e, i) => (
        <Badge key={i} data-testid="external-protection" title={e.detail}>
          {externalBadgeLabel(e, e.triggerPrice ? price(e.triggerPrice, p.symbol, tick) : null)}
        </Badge>
      ))}
    </div>
  );
}

export function PositionsTable({ positions, actions = true, editable = true, accountNames }: { positions: PositionView[]; actions?: boolean; editable?: boolean; accountNames?: Map<string, string> }) {
  const [editing, setEditing] = useState<PositionView | null>(null);
  const tickOf = usePriceTicks();
  const accounts = useApp((s) => s.accounts);
  const close = (p: PositionView, fraction: number) =>
    attempt(async () => {
      const result = await api.post<OrderResult>(`/positions/${p.accountId}/${p.symbol}/close`, { fraction, positionId: p.id, clientOrderId: `ui:${crypto.randomUUID()}` });
      if (result.order.status === 'REJECTED') throw new Error(result.order.rejectReason ?? 'Close order was rejected');
      return result;
    });
  return (
    <>
      <Table
        head={[...(accountNames ? ['Account'] : []), 'Symbol', 'Side', 'Size', 'Entry', 'Mark', 'Liq. price', 'Margin', 'Lev.', 'Stop / Target', 'Unrealized', ...(actions ? [''] : [])]}
        empty={positions.length === 0 && 'No open positions.'}
      >
        {positions.map((p) => (
          // The Dashboard lists every account's positions together, and an id is only unique in its account.
          <tr key={`${p.accountId}:${p.id}`} data-testid="position-row">
            {accountNames && <td className="text-ink-2">{accountNames.get(p.accountId)}</td>}
            <td className="font-semibold">{p.symbol}</td>
            <td>{sideBadge(p.side)}{p.marginMode && <span className="ml-1 text-xs capitalize text-ink-3">{p.marginMode}</span>}</td>
            <td className="num">{qty(p.quantity)}</td>
            <td className="num">{price(p.entryPrice, p.symbol, tickOf(p.accountId, p.symbol))}</td>
            <td className="num">{price(p.markPrice, p.symbol, tickOf(p.accountId, p.symbol))}</td>
            <td className="num text-warn">{price(p.liquidationPrice, p.symbol, tickOf(p.accountId, p.symbol))}</td>
            <td className="num">{money(p.margin)}</td>
            <td className="num">{p.leverage}x</td>
            <td className="num text-ink-2">
              {p.stopLoss ? price(p.stopLoss, p.symbol, tickOf(p.accountId, p.symbol)) : '–'} / {p.takeProfit ? price(p.takeProfit, p.symbol, tickOf(p.accountId, p.symbol)) : '–'}
              <ProtectionExtras p={p} tick={tickOf(p.accountId, p.symbol)} />
            </td>
            <td className={cn('num font-semibold', pnlClass(p.unrealizedPnl))}>{signedMoney(p.unrealizedPnl)}</td>
            {actions && (
              <td>
                {p.closeSupported === false ? (
                  <div className="text-right text-xs text-ink-3">Close in {exchangeName(exchangeIdOf(accounts.find((a) => a.id === p.accountId)?.venue ?? 'OKX_LIVE') ?? 'okx')}</div>
                ) : <div className="flex justify-end gap-1">
                  {editable && <Button size="icon" variant="ghost" aria-label={`Edit stop and target for ${p.symbol}`} onClick={() => setEditing(p)}><Pencil /></Button>}
                  <Button size="sm" onClick={() => close(p, 0.5)}>Close 50%</Button>
                  <Button size="sm" variant="danger" onClick={() => close(p, 1)}>Close</Button>
                </div>}
              </td>
            )}
          </tr>
        ))}
      </Table>
      {editing && <ProtectionDialog position={editing} onClose={() => setEditing(null)} />}
    </>
  );
}

const ORDER_LABEL: Record<Order['type'], string> = { MARKET: 'Market', LIMIT: 'Limit', STOP_MARKET: 'Stop loss', TAKE_PROFIT_MARKET: 'Take profit', TRAILING_STOP_MARKET: 'Trailing stop' };
const ORDER_TONE: Record<Order['status'], Tone> = { OPEN: 'info', FILLED: 'up', CANCELED: 'neutral', REJECTED: 'down' };

/**
 * Exchange orders show the size the exchange was sent; a paper close sizes itself from the
 * position. A per-fill stop (`:fill:` in its id) is a close-position order that covers only its
 * fill, so it shows that quantity, never "Position".
 */
export function orderSize(order: Order, exchange: boolean): string {
  if (exchange || order.clientOrderId?.includes(':fill:')) return order.quantity;
  return order.closePosition ? 'Position' : qty(order.quantity);
}

/** The text on a take-profit or trailing order held back until its position's stop is placed. */
export const WAITING_FOR_STOP = 'Waiting for the stop';

/**
 * Whether an order is a take profit or trailing stop the exchange does not hold yet, though it
 * shows Open. The server marks it (`waitsForStop`) from the engine's own hold: an exchange that
 * places protection after the fill (Binance) sends it once its entry is done and each fill's stop
 * has been sent. A stop that failed is the account row's unprotected-fill warning instead.
 */
export const waitsForStop = (order: Order): boolean =>
  order.status === 'OPEN' && (order.type === 'TAKE_PROFIT_MARKET' || order.type === 'TRAILING_STOP_MARKET') && order.waitsForStop === true;

export function OrdersTable({ orders, cancellable, exchange, emptyText }: Readonly<{ orders: Order[]; cancellable?: boolean; exchange: boolean; emptyText: string }>) {
  const dateTime = useDateTime();
  const tickOf = usePriceTicks();
  return (
    <Table head={['Time', 'Symbol', 'Side', 'Type', 'Size', 'Price', 'Status', 'Order', ...(cancellable ? [''] : [])]} empty={orders.length === 0 && emptyText}>
      {orders.map((o) => (
        <tr key={o.id}>
          <td className="num text-ink-2">{dateTime(o.createdAt)}</td>
          <td className="font-semibold">{o.symbol}</td>
          <td className="font-semibold">{orderSide(o.side)}</td>
          <td>{ORDER_LABEL[o.type]}{o.reduceOnly ? <span className="text-ink-3"> · reduce</span> : ''}</td>
          <td className="num">{orderSize(o, exchange)}</td>
          <td className="num">{price(o.avgFillPrice ?? o.price ?? o.triggerPrice, o.symbol, tickOf(o.accountId, o.symbol))}</td>
          <td title={o.rejectReason ?? undefined}>
            <Badge tone={ORDER_TONE[o.status]}>{o.status}</Badge>
            {waitsForStop(o) && (
              <span className="ml-1" title="Not placed on the exchange yet: it is sent once the entry is done and each fill's stop has been sent.">
                <Badge tone="warn" data-testid="waiting-for-stop">{WAITING_FOR_STOP}</Badge>
              </span>
            )}
            {o.rejectReason && <span className="ml-2 text-xs text-ink-3">{o.rejectReason}</span>}
          </td>
          <td className="num text-ink-3">{shortId(o.id)}</td>
          {cancellable && (
            <td className="text-right">
              <Button size="icon" variant="ghost" aria-label={`Cancel order ${shortId(o.id)}`} onClick={() => attempt(() => api.del(`/orders/${o.id}`))}><Trash2 /></Button>
            </td>
          )}
        </tr>
      ))}
    </Table>
  );
}

export function FillsTable({ fills, emptyText = 'No fills yet.' }: { fills: Fill[]; emptyText?: string }) {
  const dateTime = useDateTime();
  const tickOf = usePriceTicks();
  return (
    <Table head={['Time', 'Symbol', 'Side', 'Size', 'Price', 'Fee', 'Realized PnL', 'Liquidity', 'Fill']} empty={fills.length === 0 && emptyText}>
      {fills.map((f) => (
        <tr key={f.id} data-testid="fill-row">
          <td className="num text-ink-2">{dateTime(f.ts)}</td>
          <td className="font-semibold">{f.symbol}</td>
          <td className="font-semibold">{orderSide(f.side)}</td>
          <td className="num">{qty(f.quantity)}</td>
          <td className="num">{price(f.price, f.symbol, tickOf(f.accountId, f.symbol))}</td>
          <td className="num">{money(f.fee, 4)}</td>
          <td className={cn('num', pnlClass(f.realizedPnl))}>{signedMoney(f.realizedPnl)}</td>
          <td>{f.liquidity === 'LIQUIDATION' ? <Badge tone="down">Liquidation</Badge> : <span className="text-ink-2">{f.liquidity === 'MAKER' ? 'Maker' : 'Taker'}</span>}</td>
          <td className="num text-ink-3">{shortId(f.id)}</td>
        </tr>
      ))}
    </Table>
  );
}

export function ClosedPositionsTable({ positions }: { positions: Position[] }) {
  const dateTime = useDateTime();
  const tickOf = usePriceTicks();
  return (
    <Table head={['Closed', 'Symbol', 'Side', 'Max size', 'Entry', 'Exit', 'Gross PnL', 'Fees', 'Funding', 'Net PnL', 'Result']} empty={positions.length === 0 && 'No closed positions yet.'}>
      {positions.map((p) => {
        const net = Number(p.realizedPnl) - Number(p.feesPaid) - Number(p.fundingPaid);
        return (
          <tr key={p.id}>
            <td className="num text-ink-2">{dateTime(p.closedAt)}</td>
            <td className="font-semibold">{p.symbol}</td>
            <td>{sideBadge(p.side)}</td>
            <td className="num">{qty(p.maxQuantity)}</td>
            <td className="num">{price(p.entryPrice, p.symbol, tickOf(p.accountId, p.symbol))}</td>
            <td className="num">{price(p.exitPrice, p.symbol, tickOf(p.accountId, p.symbol))}</td>
            <td className={cn('num', pnlClass(p.realizedPnl))}>{signedMoney(p.realizedPnl)}</td>
            <td className="num">{money(p.feesPaid)}</td>
            <td className="num">{signedMoney(Number(p.fundingPaid) * -1, 4)}</td>
            <td className={cn('num font-semibold', pnlClass(net))}>{signedMoney(net)}</td>
            <td>{p.status === 'LIQUIDATED' ? <Badge tone="down">Liquidated</Badge> : <Badge>Closed</Badge>}</td>
          </tr>
        );
      })}
    </Table>
  );
}

export function LedgerTable({ events }: { events: LedgerEvent[] }) {
  const dateTime = useDateTime();
  return (
    <Table head={['#', 'Time', 'Event', 'Wallet change', 'Margin change', 'Wallet after', 'Memo']} empty={events.length === 0 && 'The ledger is empty.'}>
      {events.map((e) => (
        <tr key={e.id}>
          <td className="num text-ink-3">{e.seq}</td>
          <td className="num text-ink-2">{dateTime(e.ts)}</td>
          <td className="text-xs font-semibold">{e.type.replaceAll('_', ' ')}</td>
          <td className={cn('num', pnlClass(e.amount))}>{Number(e.amount) === 0 ? '–' : signedMoney(e.amount, 4)}</td>
          <td className="num text-ink-2">{Number(e.marginDelta) === 0 ? '–' : signedMoney(e.marginDelta, 4)}</td>
          <td className="num">{money(e.walletAfter, 4)}</td>
          <td className="text-ink-3">{e.memo}</td>
        </tr>
      ))}
    </Table>
  );
}

const OUTCOME: Record<DecisionOutcome, { label: string; tone: Tone }> = {
  HOLD: { label: 'Hold', tone: 'neutral' },
  ANALYSIS_ONLY: { label: 'Analysis only', tone: 'info' },
  SIGNAL: { label: 'Suggested', tone: 'accent' },
  SIGNAL_DISMISSED: { label: 'Dismissed', tone: 'neutral' },
  SIGNAL_EXPIRED: { label: 'Expired', tone: 'neutral' },
  EXECUTED: { label: 'Executed', tone: 'up' },
  ORDER_PLACED: { label: 'Order resting', tone: 'info' },
  ORDER_REJECTED: { label: 'Order rejected', tone: 'down' },
  RISK_REJECTED: { label: 'Risk rejected', tone: 'warn' },
  INVALID_OUTPUT: { label: 'Invalid AI output', tone: 'down' },
  AI_ERROR: { label: 'AI error', tone: 'down' },
  DATA_ERROR: { label: 'Data error', tone: 'warn' },
};

/** What started a cycle, as the decision details say it. */
const TRIGGERS: Record<DecisionRecord['trigger'], string> = {
  SCHEDULE: 'Schedule',
  RUN_ONCE: 'Run once',
  ANALYZE: 'Analyze now',
  POSITION_CHANGE: 'A position changed',
};

export const OutcomeBadge =({ outcome }: { outcome: DecisionOutcome }) => <Badge tone={OUTCOME[outcome].tone}>{OUTCOME[outcome].label}</Badge>;
export const OUTCOME_OPTIONS = Object.entries(OUTCOME).map(([value, o]) => ({ value: value as DecisionOutcome, label: o.label }));

export const actionTone = (action?: string): Tone => (action === 'LONG' ? 'rise' : action === 'SHORT' ? 'fall' : action === 'CLOSE' ? 'accent' : 'neutral');

export function DecisionList({ decisions, selected, onSelect, emptyText }: { decisions: DecisionRecord[]; selected?: string; onSelect(d: DecisionRecord): void; emptyText: string }) {
  const dateTime = useDateTime();
  if (decisions.length === 0) return <p className="px-5 py-8 text-center text-[13px] text-ink-3">{emptyText}</p>;
  return (
    <ul className="divide-y divide-line">
      {decisions.map((d) => (
        <li key={d.id}>
          <button
            type="button"
            data-testid="decision-row"
            onClick={() => onSelect(d)}
            className={cn('flex w-full flex-col gap-1 px-5 py-2.5 text-left transition-colors hover:bg-surface-2', selected === d.id && 'bg-surface-2')}
          >
            <span className="flex flex-wrap items-center gap-2">
              <span className="text-[13px] font-semibold">{d.agentName}</span>
              <span className="num text-xs text-ink-2">{d.symbol}</span>
              {d.decision && <Badge tone={actionTone(d.decision.action)}>{d.decision.action}</Badge>}
              <OutcomeBadge outcome={d.outcome} />
              <span className="num ml-auto text-[11px] text-ink-3">{dateTime(d.ts)}</span>
            </span>
            <span className="line-clamp-1 text-xs text-ink-3">{d.decision?.reason.replace(/^\[DEMO[^\]]*\]\s*/, '') ?? d.outcomeDetail ?? 'No decision'}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

const Row = ({ label, children }: { label: string; children: React.ReactNode }) => (
  <div className="flex justify-between gap-4 py-1 text-[13px]">
    <span className="text-ink-3">{label}</span>
    <span className="num min-w-0 text-right break-words">{children}</span>
  </div>
);

const protectionText = (p: Protection) => `SL ${p.stopLoss ?? '–'} · TP ${p.takeProfit ?? '–'} · trailing ${trailingText(p.trailingStop)}`;

export function DecisionDetail({ decision: d }: { decision: DecisionRecord }) {
  const dateTime = useDateTime();
  const tick = usePriceTicks()(d.accountId, d.symbol);
  const [showRaw, setShowRaw] = useState(false);
  const ai = d.decision;
  return (
    <div className="space-y-4 p-5 pt-3" data-testid="decision-detail">
      <div className="flex flex-wrap items-center gap-2">
        {ai && <Badge tone={actionTone(ai.action)}>{ai.action}</Badge>}
        <OutcomeBadge outcome={d.outcome} />
        <Badge tone={d.source === 'REPLAY' ? 'info' : 'accent'}>{d.source === 'REPLAY' ? 'Replay' : 'Live data'}</Badge>
        <VenueBadge venue={d.venue} />
        {d.isMock && <Badge tone="info">Mock AI</Badge>}
      </div>

      <section>
        <Row label="Time">{dateTime(d.ts)}</Row>
        <Row label="Run by">{TRIGGERS[d.trigger] ?? d.trigger}</Row>
        <Row label="Agent">{d.agentName}</Row>
        <Row label="Model">{d.model}</Row>
        <Row label="Symbol">{d.symbol} · {d.timeframe}</Row>
        {d.snapshot && <Row label="Bid / Ask">{price(d.snapshot.bid, d.symbol, tick)} / {price(d.snapshot.ask, d.symbol, tick)}</Row>}
        {d.snapshot && <Row label="Mark · funding">{price(d.snapshot.mark, d.symbol, tick)} · {d.snapshot.fundingRate ? pct(Number(d.snapshot.fundingRate) * 100, 4) : 'n/a'}</Row>}
        {d.indicators && <Row label="RSI · EMA20 · EMA50">{d.indicators.rsi14?.toFixed(1) ?? '–'} · {money(d.indicators.ema20)} · {money(d.indicators.ema50)}</Row>}
      </section>

      {d.ownerMessage !== undefined && (
        <section data-testid="decision-message">
          <h3 className="mb-1 text-xs font-semibold text-ink-2">Your message</h3>
          <p className="rounded-md bg-accent-soft px-3 py-2 text-[13px] leading-relaxed">{d.ownerMessage}</p>
        </section>
      )}

      {d.attempts?.map((attempt, n) => (
        <section key={n} data-testid="decision-attempt">
          <h3 className="mb-1 text-xs font-semibold text-ink-2">Refused try {n + 1}: asked again</h3>
          <p className="rounded-md bg-surface-2 px-3 py-2 text-[13px] leading-relaxed">
            {attempt.decision ? `${attempt.decision.action} ${attempt.decision.symbol}. ` : ''}
            {attempt.outcomeDetail ?? attempt.outcome}
          </p>
          <p className="mt-1 text-[11px] text-ink-3">The model was shown this reason and decided again. What follows is its last try.</p>
        </section>
      ))}

      {ai && (
        <section>
          <h3 className="mb-1 text-xs font-semibold text-ink-2">AI proposal</h3>
          <p className="rounded-md bg-surface-2 px-3 py-2 text-[13px] leading-relaxed">{ai.reason}</p>
          <p className="mt-1 text-[11px] text-ink-3">The model's own explanation. It is unverified and does not show the trade is sound. DYOR.</p>
          <div className="mt-2">
            <Row label="Order">{ai.orderType}{ai.entryPrice ? ` @ ${ai.entryPrice}` : ''}</Row>
            <Row label="Stop / Target">{ai.stopLoss ?? '–'} / {ai.takeProfit ?? '–'}</Row>
            {ai.trailingStop !== undefined && <Row label="Trailing stop">{ai.trailingStop === null ? 'Remove' : trailingText(ai.trailingStop)}</Row>}
            <Row label="Confidence (uncalibrated)">{(ai.confidence * 100).toFixed(0)}%</Row>
          </div>
        </section>
      )}

      {d.news && (
        <section data-testid="decision-news">
          <h3 className="mb-1 text-xs font-semibold text-ink-2">Headlines the AI saw ({d.news.length})</h3>
          {d.newsError && <p className="mb-1 text-xs text-warn">{d.newsError}</p>}
          <ul className="space-y-1">
            {d.news.map((item) => (
              <li key={item.id} className="text-xs text-ink-2">
                <span className="text-ink-3">{item.source} · {dateTime(item.publishedAt)}</span>
                <span className="block">{item.title}</span>
              </li>
            ))}
          </ul>
          <p className="mt-1 text-[11px] text-ink-3">Third-party text, unverified.</p>
        </section>
      )}

      {d.risk && (
        <section data-testid="risk-checks">
          <h3 className="mb-1 text-xs font-semibold text-ink-2">Risk engine: {d.risk.approved ? 'approved' : 'rejected'}</h3>
          <ul className="space-y-1">
            {d.risk.checks.map((c) => (
              <li key={c.id} className="flex items-start gap-2 text-[13px]">
                {c.passed ? <CircleCheck className="mt-0.5 size-4 shrink-0 text-up" /> : <CircleX className="mt-0.5 size-4 shrink-0 text-down" />}
                <span>
                  {c.label}
                  <span className="block text-xs text-ink-3">{c.detail}</span>
                </span>
              </li>
            ))}
          </ul>
          {d.risk.sized && (
            <div className="mt-2">
              <Row label="Sized quantity">{d.risk.sized.quantity}</Row>
              <Row label="Notional · margin">{money(d.risk.sized.notional)} · {money(d.risk.sized.margin)}</Row>
              <Row label="Risk budget">{money(d.risk.sized.riskAmount)} USDT at {d.risk.sized.leverage}x</Row>
            </div>
          )}
        </section>
      )}

      <section>
        <h3 className="mb-1 text-xs font-semibold text-ink-2">Execution</h3>
        <Row label="Result">{d.outcomeDetail ?? 'No order placed'}</Row>
        {d.protectionBefore && <Row label="Protection before">{protectionText(d.protectionBefore)}</Row>}
        {d.protectionAfter && <Row label="Protection after">{protectionText(d.protectionAfter)}</Row>}
        <Row label="Order ID">{shortId(d.orderId)}</Row>
        <Row label="Fill IDs">{d.fillIds.length ? d.fillIds.map(shortId).join(', ') : '–'}</Row>
        <Row label="Latency">{d.latencyMs === null ? '–' : `${d.latencyMs} ms`}</Row>
        <Row label="Tokens in / out">{d.inputTokens ?? '–'} / {d.outputTokens ?? '–'}</Row>
        <Row label="Estimated cost">{d.estimatedCost === null ? 'Unknown (set prices in Settings)' : `$${d.estimatedCost}`}</Row>
      </section>

      {d.validationError && <p className="rounded-md bg-down-soft px-3 py-2 text-[13px] text-down">Rejected output: {d.validationError}</p>}
      {d.rawResponse && (
        <section>
          <Button size="sm" variant="ghost" onClick={() => setShowRaw(!showRaw)}>{showRaw ? 'Hide' : 'Show'} raw AI response</Button>
          {showRaw && <pre className="num mt-2 max-h-56 overflow-auto rounded-md bg-surface-2 p-3 text-[11px] break-words whitespace-pre-wrap">{d.rawResponse}</pre>}
        </section>
      )}
    </div>
  );
}
