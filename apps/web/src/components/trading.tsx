import { CircleCheck, CircleX, Pencil, Plus, Trash2, X } from 'lucide-react';
import { useState } from 'react';
import { INSTRUMENTS, MAX_TRAILING_STAGES } from '@mochiprep/shared';
import type {
  AccountVenue,
  DecisionOutcome,
  DecisionRecord,
  ExchangeClosedPosition,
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
import { actionLabel, sideLabel } from '@/lib/effect';
import { UNKNOWN_TICK, money, pct, pnlClass, price, qty, shortId, signedMoney } from '@/lib/format';
import { NEW_ROW, aiStagesText, externalBadgeLabel, isDecimal, isStaged, lacksStop, rowProblem, rowsOf, sameRow, shiftPoint, stagesText, trailingChange, trailingText, type StageRow } from '@/lib/protection';
import { directionTerm } from '@/lib/terms';
import { demoLabel, exchangeIdOf, exchangeName, supportsTrailingSpread, supportsTrailingStages, supportsTrailingStop, untriedStagesNote, venueSuffix } from '@/lib/venue';
import { formatDateTime, formatShortTime } from '@/lib/display';
import { cn } from '@/lib/utils';
import { attempt, useApp, useDateTime, usePriceTicks, useQuery, useSourceAccounts } from '@/store';
import { Badge, Button, Dialog, Field, Input, Segmented, Select, Table, type Tone } from './ui';
import { msg, t, tc } from '@/lib/i18n';

export function AccountPicker({ allowAll, className }: { allowAll?: boolean; className?: string }) {
  const accounts = useSourceAccounts();
  const accountId = useApp((s) => s.accountId);
  const setAccountId = useApp((s) => s.setAccountId);
  const value = accountId && accounts.some((a) => a.id === accountId) ? accountId : allowAll ? '' : (accounts[0]?.id ?? '');
  return (
    <Select aria-label={t('Paper account')} className={cn('w-56', className)} value={value} onChange={(e) => setAccountId(e.target.value || null)}>
      {allowAll && <option value="">{t('All accounts')}</option>}
      {accounts.length === 0 && !allowAll && <option value="">{t('No accounts yet')}</option>}
      <GroupedAccountOptions accounts={accounts} />
    </Select>
  );
}

/** The accounts as options, under one `optgroup` per group only when there is more than one. */
export function GroupedAccountOptions({ accounts }: Readonly<{ accounts: PaperAccount[] }>) {
  const groups = groupAccounts(accounts);
  const options = (list: PaperAccount[]) => list.map((a) => <option key={a.id} value={a.id}>{a.name}{venueSuffix(a.venue, a.marketExchange)}</option>);
  if (groups.length <= 1) return <>{options(groups[0]?.accounts ?? [])}</>;
  return <>{groups.map((g) => <optgroup key={g.key} label={g.title}>{options(g.accounts)}</optgroup>)}</>;
}

/** OKX's live badge keeps its text; another exchange's are named for it, with the live one in the real-money colour. */
export function VenueBadge({ venue }: { venue: AccountVenue }) {
  if (venue === 'OKX_LIVE') return <Badge tone="down">{t('Real money')}</Badge>;
  if (venue === 'BYBIT_LIVE') return <Badge tone="down">Bybit</Badge>;
  if (venue === 'BINANCE_LIVE') return <Badge tone="down">Binance</Badge>;
  if (venue === 'PAPER') return <Badge>{t('Paper')}</Badge>;
  return <Badge tone="info">{demoLabel(venue)}</Badge>;
}

/** The account in view: the picked one if it belongs to this source, else the first. */
export function useCurrentAccount() {
  const accounts = useSourceAccounts();
  const accountId = useApp((s) => s.accountId);
  return accounts.find((a) => a.id === accountId) ?? accounts[0];
}

/** A time short enough for a table; the full one, with its offset, is on hover. */
export function When({ ts }: Readonly<{ ts: number | null | undefined }>) {
  const zone = useApp((s) => s.timeZone);
  return <time title={formatDateTime(ts, zone)} dateTime={ts ? new Date(ts).toISOString() : undefined}>{formatShortTime(ts, zone)}</time>;
}

export const sideBadge = (side: Position['side']) => <Badge tone={side === 'LONG' ? 'rise' : 'fall'}>{directionTerm(side)}</Badge>;
const orderSide = ({ side, effect }: Order | Fill) => <span className={cn('whitespace-nowrap', side === 'BUY' ? 'text-rise' : 'text-fall')}>{sideLabel(side, effect)}</span>;

type TrailKind = TrailingStopSpec['kind'] | 'NONE';

/** The trailing kinds the dialog offers: Price (a spread) only where the exchange can trail by one. */
export function trailKindOptions(canSpread: boolean): { value: TrailKind; label: string }[] {
  const options: { value: TrailKind; label: string }[] = [{ value: 'NONE', label: t('None') }, { value: 'RATIO', label: t('Percent') }];
  return canSpread ? [...options, { value: 'SPREAD', label: t('Price') }] : options;
}

// New rows have no stage number yet; this gives each a key that stays when a row above is removed.
let newRows = 0;

/** Several trailing stops at once. Each is an order of its own, and the first to fill leaves the rest in place. */
export function TrailingRows({ rows, before, stopLoss, canSpread, note, onChange }: Readonly<{ rows: StageRow[]; before: StageRow[]; stopLoss: string; canSpread: boolean; note?: string | null; onChange(rows: StageRow[]): void }>) {
  const set = (index: number, patch: Partial<StageRow>) => onChange(rows.map((row, i) => (i === index ? { ...row, ...patch } : row)));
  return (
    <div className="space-y-3">
      <span className="block text-xs font-semibold text-ink-2">{t('Trailing stops')}</span>
      {rows.map((row, i) => {
        const was = before.find((b) => b.stage !== undefined && b.stage === row.stage);
        return (
          <div key={row.key ?? `stage-${row.stage}`} className="rounded-md border border-line p-3" data-testid="trailing-row">
            <div className="grid grid-cols-2 items-end gap-3 sm:grid-cols-3">
              <Field label={t('Trail by')}>
                <Select value={row.kind} onChange={(e) => set(i, { kind: e.target.value as StageRow['kind'], callback: '' })}>
                  <option value="RATIO">{t('Percent')}</option>
                  {canSpread && <option value="SPREAD">{t('Price')}</option>}
                </Select>
              </Field>
              <Field label={row.kind === 'RATIO' ? t('Callback (%)') : t('Callback (USDT)')}>
                <Input inputMode="decimal" value={row.callback} onChange={(e) => set(i, { callback: e.target.value })} />
              </Field>
              <Field label={t('Size (%)')}><Input inputMode="numeric" value={row.sizePct} onChange={(e) => set(i, { sizePct: e.target.value })} /></Field>
              <Field label={t('Starts')} className={row.start === 'PRICE' ? undefined : 'sm:col-span-2'}>
                <Select value={row.start} onChange={(e) => set(i, { start: e.target.value as StageRow['start'] })}>
                  <option value="NOW">{t('At once')}</option>
                  <option value="BREAKEVEN">{t('At break-even')}</option>
                  <option value="PRICE">{t('At a price')}</option>
                </Select>
              </Field>
              {row.start === 'PRICE' && <Field label={t('Start price')}><Input inputMode="decimal" value={row.price} onChange={(e) => set(i, { price: e.target.value })} /></Field>}
              <Button size="sm" variant="ghost" className="mb-1 justify-self-end max-sm:col-start-2" onClick={() => onChange(rows.filter((_, j) => j !== i))}><X /> {t('Remove')}</Button>
            </div>
            {was?.active && !sameRow(row, was) && <p className="mt-2 text-[11px] text-ink-3">{t('Changed: this one starts over and loses the best price it had tracked.')}</p>}
          </div>
        );
      })}
      {rows.length < MAX_TRAILING_STAGES && <Button size="sm" onClick={() => onChange([...rows, { ...NEW_ROW, key: `new-${++newRows}` }])}><Plus /> {t('Add trailing stop')}</Button>}
      {lacksStop(stopLoss, rows) && (
        <p className="rounded-md bg-warn-soft px-3 py-2 text-xs text-warn" data-testid="no-stop">{t('Nothing closes the whole position from the start. Set a stop loss, or a trailing stop of 100% that starts at once.')}</p>
      )}
      {note && isStaged(rows) && <p className="rounded-md bg-warn-soft px-3 py-2 text-xs text-warn" data-testid="untried-stages">{note}</p>}
    </div>
  );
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
  const [before] = useState(() => rowsOf(position));
  const [rows, setRows] = useState(before);
  const [saving, setSaving] = useState(false);
  const toast = useApp((s) => s.toast);
  const tickOf = usePriceTicks();
  const venue = useApp((s) => s.accounts.find((a) => a.id === position.accountId)?.venue ?? 'PAPER');
  const { data: plugins } = useQuery(() => api.get<ExchangePluginList>('/exchange-plugins'), [], ['exchange']);
  // The core refuses a trailing stop on an exchange whose plugin cannot hold one, so it is not offered.
  const canTrail = supportsTrailingStop(venue, plugins);
  // Nor a price spread where the exchange trails by a ratio only (Binance).
  const canSpread = supportsTrailingSpread(venue, plugins);
  const canStage = supportsTrailingStages(venue, plugins);
  const save = async () => {
    const problem = canStage ? rows.map(rowProblem).find((p) => p !== null) : undefined;
    if (problem) return toast('error', problem);
    if (!canStage && kind !== 'NONE' && !isDecimal(callback)) return toast('error', t('Enter the callback as a positive number'));
    const trailingStop: TrailingStopSpec | null =
      kind === 'NONE' ? null : { kind, callback: kind === 'RATIO' ? shiftPoint(callback, -2) : callback.trim(), activationPrice: activation.trim() || null };
    let trailing: ReturnType<typeof trailingChange> = {};
    if (canStage) trailing = trailingChange(rows, before, true);
    else if (trailEdited) trailing = { trailingStop };
    setSaving(true);
    const result = await attempt(() =>
      api.put<{ pending: boolean }>(`/positions/${position.accountId}/${position.symbol}/protection`, {
        stopLoss: stop.trim() || null,
        takeProfit: target.trim() || null,
        keepTakeProfit: !targetEdited,
        ...trailing,
      }),
    );
    setSaving(false);
    if (!result) return;
    // On OKX an unanswered placement is resolved later; the dialog must not claim it is in force.
    // The edit stopped there, and confirming that one placement does not send what came after it.
    if (result.pending) {
      const name = exchangeName(exchangeIdOf(venue) ?? 'okx');
      toast('warn', t('Sent to {name}, awaiting confirmation. The old protection stays until {name} confirms. If you changed more than one thing, check the position then: the rest may not have been done, and you need to set it again.', { name }));
    }
    onClose();
  };
  return (
    <Dialog open onOpenChange={onClose} title={t('Protection for {symbol}', { symbol: position.symbol })} description={t('{side} {quantity} from {entryPrice}. Leave a field empty to remove it.', { side: directionTerm(position.side), quantity: qty(position.quantity), entryPrice: price(position.entryPrice, position.symbol, tickOf(position.accountId, position.symbol)) })}>
      <div className="grid grid-cols-2 gap-3">
        <Field label={t('Stop loss')}><Input inputMode="decimal" value={stop} onChange={(e) => setStop(e.target.value)} /></Field>
        <Field label={t('Take profit')}><Input inputMode="decimal" value={target} onChange={(e) => { setTarget(e.target.value); setTargetEdited(true); }} /></Field>
      </div>
      <div className="mt-4 space-y-3">
        {canStage && <TrailingRows rows={rows} before={before} stopLoss={stop} canSpread={canSpread} note={untriedStagesNote(venue)} onChange={setRows} />}
        {!canStage && canTrail && <div className="flex items-center justify-between gap-3">
          <span className="text-xs font-semibold text-ink-2">{t('Trailing stop')}</span>
          <Segmented<TrailKind>
            label={t('Trailing stop kind')}
            value={kind}
            onChange={(value) => { setKind(value); setTrailEdited(true); }}
            options={trailKindOptions(canSpread)}
          />
        </div>}
        {!canStage && canTrail && kind !== 'NONE' && (
          <div className="grid grid-cols-2 gap-3">
            <Field label={kind === 'RATIO' ? t('Callback (%)') : t('Callback (USDT)')}>
              <Input aria-label={t('Trailing callback')} inputMode="decimal" value={callback} onChange={(e) => { setCallback(e.target.value); setTrailEdited(true); }} />
            </Field>
            <Field label={t('Activation price')} hint={t('Optional')}>
              <Input aria-label={t('Trailing activation price')} inputMode="decimal" value={activation} onChange={(e) => { setActivation(e.target.value); setTrailEdited(true); }} />
            </Field>
          </div>
        )}
        {position.externalProtection.length > 0 && (
          <p className="text-xs text-ink-3">{t('Orders marked External were placed on {name} itself, and MochiPrep never changes them. Cancel pending marks an old MochiPrep order that {name} has not yet confirmed cancelled; MochiPrep keeps retrying it.', { name: exchangeName(exchangeIdOf(venue) ?? 'okx') })}</p>
        )}
      </div>
      <div className="mt-4 flex justify-end gap-2">
        <Button onClick={onClose}>{t('Cancel')}</Button>
        <Button variant="primary" onClick={save} disabled={saving}>{t('Save')}</Button>
      </div>
    </Dialog>
  );
}

/** Trailing trigger and the owner's own OKX-app orders, under the fixed stop and target. */
function ProtectionExtras({ p, tick }: { p: PositionView; tick: string | undefined }) {
  const trail = p.trailingStop;
  const stages = p.trailingStages ?? [];
  if (!trail && stages.length === 0 && p.externalProtection.length === 0) return null;
  return (
    <div className="mt-0.5 flex flex-wrap justify-end gap-1 text-[11px]">
      {trail && (
        <Badge tone="info" data-testid="trailing-trigger">
          {t('Trail {detail}', { detail: trail.triggerPrice ? price(trail.triggerPrice, p.symbol, tick) : trailingText(trail) })}
        </Badge>
      )}
      {stages.map((s) => (
        <Badge key={s.stage} tone="info" data-testid="trailing-stage">
          {t('Trail {detail}', { detail: `${s.sizePct}% ${s.triggerPrice ? price(s.triggerPrice, p.symbol, tick) : trailingText(s)}` })}
        </Badge>
      ))}
      {p.externalProtection.map((e, i) => (
        <Badge key={i} data-testid="external-protection" title={e.detail}>
          {externalBadgeLabel(e, e.triggerPrice ? price(e.triggerPrice, p.symbol, tick) : null)}
        </Badge>
      ))}
    </div>
  );
}

const MARGIN_MODE: Record<string, string> = { isolated: msg('Isolated'), cross: msg('Cross') };

export function PositionsTable({ positions, actions = true, editable = true, accountNames }: { positions: PositionView[]; actions?: boolean; editable?: boolean; accountNames?: Map<string, string> }) {
  const [editing, setEditing] = useState<PositionView | null>(null);
  const tickOf = usePriceTicks();
  const accounts = useApp((s) => s.accounts);
  const close = (p: PositionView, fraction: number) =>
    attempt(async () => {
      const result = await api.post<OrderResult>(`/positions/${p.accountId}/${p.symbol}/close`, { fraction, positionId: p.id, clientOrderId: `ui:${crypto.randomUUID()}` });
      if (result.order.status === 'REJECTED') throw new Error(result.order.rejectReason ?? t('Close order was rejected'));
      return result;
    });
  return (
    <>
      <Table
        head={[...(accountNames ? [t('Account')] : []), t('Symbol'), t('Side'), { figure: t('Size') }, { figure: t('Entry') }, { figure: t('Mark') }, { figure: t('Liq. price') }, { figure: t('Margin') }, { figure: t('Lev.') }, { figure: t('Stop / Target') }, { figure: t('Unrealized') }, ...(actions ? [''] : [])]}
        empty={positions.length === 0 && t('No open positions.')}
      >
        {positions.map((p) => (
          // The Dashboard lists every account's positions together, and an id is only unique in its account.
          <tr key={`${p.accountId}:${p.id}`} data-testid="position-row">
            {accountNames && <td className="text-ink-2">{accountNames.get(p.accountId)}</td>}
            <td className="font-semibold">{p.symbol}</td>
            <td>{sideBadge(p.side)}{p.marginMode && <span className="ml-1 text-xs text-ink-3">{t(MARGIN_MODE[p.marginMode] ?? p.marginMode)}</span>}</td>
            <td className="num text-right">{qty(p.quantity)}</td>
            <td className="num text-right">{price(p.entryPrice, p.symbol, tickOf(p.accountId, p.symbol))}</td>
            <td className="num text-right">{price(p.markPrice, p.symbol, tickOf(p.accountId, p.symbol))}</td>
            <td className="num text-right text-warn">{price(p.liquidationPrice, p.symbol, tickOf(p.accountId, p.symbol))}</td>
            <td className="num text-right">{money(p.margin)}</td>
            <td className="num text-right">{p.leverage}x</td>
            <td className="num text-right text-ink-2">
              {p.stopLoss ? price(p.stopLoss, p.symbol, tickOf(p.accountId, p.symbol)) : '–'} / {p.takeProfit ? price(p.takeProfit, p.symbol, tickOf(p.accountId, p.symbol)) : '–'}
              <ProtectionExtras p={p} tick={tickOf(p.accountId, p.symbol)} />
            </td>
            <td className={cn('num text-right font-semibold', pnlClass(p.unrealizedPnl))}>{signedMoney(p.unrealizedPnl)}</td>
            {actions && (
              <td>
                {p.closeSupported === false ? (
                  <div className="text-right text-xs text-ink-3">{t('Close in {name}', { name: exchangeName(exchangeIdOf(accounts.find((a) => a.id === p.accountId)?.venue ?? 'OKX_LIVE') ?? 'okx') })}</div>
                ) : <div className="flex justify-end gap-1">
                  {editable && <Button size="icon" variant="ghost" aria-label={t('Edit stop and target for {symbol}', { symbol: p.symbol })} onClick={() => setEditing(p)}><Pencil /></Button>}
                  <Button size="sm" onClick={() => close(p, 0.5)}>{t('Close 50%')}</Button>
                  <Button size="sm" variant="danger" onClick={() => close(p, 1)}>{tc('position', 'Close')}</Button>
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

const ORDER_LABEL: Record<Order['type'], string> = { MARKET: msg('Market'), LIMIT: msg('Limit'), STOP_MARKET: msg('Stop loss'), TAKE_PROFIT_MARKET: msg('Take profit'), TRAILING_STOP_MARKET: msg('Trailing stop') };
const ORDER_STATUS: Record<Order['status'], string> = { OPEN: msg('Resting'), FILLED: msg('Filled'), CANCELED: msg('Canceled'), REJECTED: msg('Rejected') };
const ORDER_TONE: Record<Order['status'], Tone> = { OPEN: 'info', FILLED: 'up', CANCELED: 'neutral', REJECTED: 'down' };

/**
 * Exchange orders show the size the exchange was sent; a paper close sizes itself from the
 * position. A per-fill stop (`:fill:` in its id) is a close-position order that covers only its
 * fill, so it shows that quantity, never "Position".
 */
export function orderSize(order: Order, exchange: boolean): string {
  if (exchange || order.clientOrderId?.includes(':fill:')) return order.quantity;
  return order.closePosition ? t('Whole position') : qty(order.quantity);
}

/** The text on a take-profit or trailing order held back until its position's stop is placed. */
export const WAITING_FOR_STOP = msg('Waiting for the stop');

/**
 * Whether an order is a take profit or trailing stop the exchange does not hold yet, though it
 * shows Open. The server marks it (`waitsForStop`) from the engine's own hold: an exchange that
 * places protection after the fill (Binance) sends it once its entry is done and each fill's stop
 * has been sent. A stop that failed is the account row's unprotected-fill warning instead.
 */
export const waitsForStop = (order: Order): boolean =>
  order.status === 'OPEN' && (order.type === 'TAKE_PROFIT_MARKET' || order.type === 'TRAILING_STOP_MARKET') && order.waitsForStop === true;

export function OrdersTable({ orders, cancellable, exchange, emptyText }: Readonly<{ orders: Order[]; cancellable?: boolean; exchange: boolean; emptyText: string }>) {
  const tickOf = usePriceTicks();
  return (
    <Table head={[t('Time'), t('Symbol'), t('Side'), t('Type'), { figure: t('Size') }, { figure: t('Price') }, t('Status'), t('Order'), ...(cancellable ? [''] : [])]} empty={orders.length === 0 && emptyText}>
      {orders.map((o) => (
        <tr key={o.id}>
          <td className="num text-ink-2"><When ts={o.createdAt} /></td>
          <td className="font-semibold">{o.symbol}</td>
          <td className="font-semibold">{orderSide(o)}</td>
          <td>{t(ORDER_LABEL[o.type])}{o.reduceOnly ? <span className="text-ink-3"> {t('· reduce')}</span> : ''}</td>
          <td className="num text-right">{orderSize(o, exchange)}</td>
          <td className="num text-right">{price(o.avgFillPrice ?? o.price ?? o.triggerPrice, o.symbol, tickOf(o.accountId, o.symbol))}</td>
          <td title={o.rejectReason ?? undefined}>
            <Badge tone={ORDER_TONE[o.status]}>{t(ORDER_STATUS[o.status])}</Badge>
            {waitsForStop(o) && (
              <span className="ml-1" title={t("Not placed on the exchange yet: it is sent once the entry is done and each fill's stop has been sent.")}>
                <Badge tone="warn" data-testid="waiting-for-stop">{t(WAITING_FOR_STOP)}</Badge>
              </span>
            )}
            {o.rejectReason && <span className="ml-2 inline-block max-w-72 truncate align-bottom text-xs text-ink-3">{o.rejectReason}</span>}
          </td>
          <td className="num text-ink-3">{shortId(o.id)}</td>
          {cancellable && (
            <td className="text-right">
              <Button size="icon" variant="ghost" aria-label={t('Cancel order {id}', { id: shortId(o.id) })} onClick={() => attempt(() => api.del(`/orders/${o.id}`))}><Trash2 /></Button>
            </td>
          )}
        </tr>
      ))}
    </Table>
  );
}

export function FillsTable({ fills, emptyText = t('No fills yet.') }: Readonly<{ fills: Fill[]; emptyText?: string }>) {
  const tickOf = usePriceTicks();
  return (
    <Table head={[t('Time'), t('Symbol'), t('Side'), { figure: t('Size') }, { figure: t('Price') }, { figure: t('Fee') }, { figure: t('Realized {pnl}') }, t('Liquidity'), t('Fill')]} empty={fills.length === 0 && emptyText}>
      {fills.map((f) => (
        <tr key={f.id} data-testid="fill-row">
          <td className="num text-ink-2"><When ts={f.ts} /></td>
          <td className="font-semibold">{f.symbol}</td>
          <td className="font-semibold">{orderSide(f)}</td>
          <td className="num text-right">{qty(f.quantity)}</td>
          <td className="num text-right">{price(f.price, f.symbol, tickOf(f.accountId, f.symbol))}</td>
          <td className="num text-right">{money(f.fee, 4)}</td>
          <td className={cn('num text-right', pnlClass(f.realizedPnl))}>{signedMoney(f.realizedPnl)}</td>
          <td>{f.liquidity === 'LIQUIDATION' ? <Badge tone="down">{t('Liquidation')}</Badge> : <span className="text-ink-2">{f.liquidity === 'MAKER' ? t('Maker') : t('Taker')}</span>}</td>
          <td className="num text-ink-3">{shortId(f.id)}</td>
        </tr>
      ))}
    </Table>
  );
}

const CLOSE_RESULT: Record<ExchangeClosedPosition['status'], string> = {
  CLOSED: msg('Closed'),
  PARTLY_CLOSED: msg('Partly closed'),
  LIQUIDATED: msg('Liquidated'),
  PARTLY_LIQUIDATED: msg('Partly liquidated'),
  AUTO_DELEVERAGED: msg('Auto-deleveraged'),
};

/** The exchange's own net result where it gives one; a paper position's is worked out from its records. */
const netOf = (p: Position | ExchangeClosedPosition) => ('netPnl' in p && p.netPnl !== undefined ? Number(p.netPnl) : Number(p.realizedPnl) - Number(p.feesPaid) - Number(p.fundingPaid));

/** `price`, but a pair MochiPrep has no tick for shows its digits: rounded to 2 places, a cheap coin's price would read 0.00. */
const closedPrice = (value: string | null, symbol: string, tick: string | undefined) =>
  tick === UNKNOWN_TICK || (tick === undefined && !INSTRUMENTS[symbol]) ? (value ?? '–') : price(value, symbol, tick);

export function ClosedPositionsTable({ positions, venue }: Readonly<{ positions: (Position | ExchangeClosedPosition)[]; venue: AccountVenue | undefined }>) {
  const tickOf = usePriceTicks();
  const exchange = venue && exchangeIdOf(venue);
  // Bybit's rows are closing orders, each with the size that order closed.
  const size = exchange === 'bybit' ? t('Size') : t('Max size');
  const emptyText = exchange === 'binance' ? t('Binance does not provide closed-position records. Trades placed by MochiPrep are under Fills.') : t('No closed positions yet.');
  return (
    <Table head={[tc('time', 'Closed'), t('Symbol'), t('Side'), { figure: size }, { figure: t('Entry') }, { figure: t('Exit') }, { figure: t('Gross {pnl}') }, { figure: t('Fees') }, { figure: t('Funding') }, { figure: t('Net {pnl}') }, t('Result')]} empty={positions.length === 0 && emptyText}>
      {positions.map((p) => {
        const net = netOf(p);
        const tick = tickOf(p.accountId, p.symbol);
        const status = p.status === 'OPEN' ? 'CLOSED' : p.status;
        return (
          <tr key={p.id}>
            <td className="num text-ink-2"><When ts={p.closedAt} /></td>
            <td className="font-semibold">{p.symbol}</td>
            <td>{p.side ? sideBadge(p.side) : '–'}</td>
            <td className="num text-right">{qty(p.maxQuantity)}</td>
            <td className="num text-right">{closedPrice(p.entryPrice, p.symbol, tick)}</td>
            <td className="num text-right">{closedPrice(p.exitPrice, p.symbol, tick)}</td>
            <td className={cn('num text-right', pnlClass(p.realizedPnl))}>{signedMoney(p.realizedPnl)}</td>
            <td className="num text-right">{money(p.feesPaid)}</td>
            <td className="num text-right">{signedMoney(p.fundingPaid === null ? null : Number(p.fundingPaid) * -1, 4)}</td>
            <td className={cn('num text-right font-semibold', pnlClass(net))}>{signedMoney(net)}</td>
            <td><Badge tone={status === 'CLOSED' || status === 'PARTLY_CLOSED' ? undefined : 'down'}>{t(CLOSE_RESULT[status])}</Badge></td>
          </tr>
        );
      })}
    </Table>
  );
}

const LEDGER_EVENT: Record<LedgerEvent['type'], string> = {
  DEPOSIT: msg('Deposit'),
  TRADE_FEE: msg('Trading fee'),
  REALIZED_PNL: msg('Realized {pnl}'),
  FUNDING: msg('Funding'),
  LIQUIDATION_PENALTY: msg('Liquidation penalty'),
  MARGIN_LOCK: msg('Margin locked'),
  MARGIN_RELEASE: msg('Margin released'),
};

export function LedgerTable({ events }: { events: LedgerEvent[] }) {
  return (
    <Table head={['#', t('Time'), t('Event'), { figure: t('Wallet change') }, { figure: t('Margin change') }, { figure: t('Wallet after') }, t('Memo')]} empty={events.length === 0 && t('The ledger is empty.')}>
      {events.map((e) => (
        <tr key={e.id}>
          <td className="num text-ink-3">{e.seq}</td>
          <td className="num text-ink-2"><When ts={e.ts} /></td>
          <td className="text-xs font-semibold">{LEDGER_EVENT[e.type] ? t(LEDGER_EVENT[e.type]) : e.type}</td>
          <td className={cn('num text-right', pnlClass(e.amount))}>{Number(e.amount) === 0 ? '–' : signedMoney(e.amount, 4)}</td>
          <td className="num text-right text-ink-2">{Number(e.marginDelta) === 0 ? '–' : signedMoney(e.marginDelta, 4)}</td>
          <td className="num text-right">{money(e.walletAfter, 4)}</td>
          <td className="text-ink-3">{e.memo}</td>
        </tr>
      ))}
    </Table>
  );
}

const OUTCOME: Record<DecisionOutcome, { label: string; tone: Tone }> = {
  HOLD: { label: msg('Hold'), tone: 'neutral' },
  ANALYSIS_ONLY: { label: msg('Analysis only'), tone: 'info' },
  SIGNAL: { label: msg('Suggested'), tone: 'accent' },
  SIGNAL_DISMISSED: { label: msg('Dismissed'), tone: 'neutral' },
  SIGNAL_EXPIRED: { label: msg('Expired'), tone: 'neutral' },
  EXECUTED: { label: msg('Executed'), tone: 'up' },
  ORDER_PLACED: { label: msg('Order resting'), tone: 'info' },
  ORDER_REJECTED: { label: msg('Order rejected'), tone: 'down' },
  RISK_REJECTED: { label: msg('Risk rejected'), tone: 'warn' },
  INVALID_OUTPUT: { label: msg('Invalid AI output'), tone: 'down' },
  AI_ERROR: { label: msg('AI error'), tone: 'down' },
  DATA_ERROR: { label: msg('Data error'), tone: 'warn' },
};

/** What started a cycle, as the decision details say it. */
export const TRIGGERS: Record<DecisionRecord['trigger'], string> = {
  SCHEDULE: msg('Schedule'),
  RUN_ONCE: msg('Run once'),
  ANALYZE: msg('Analyze now'),
  POSITION_CHANGE: msg('A position changed'),
};

export const OutcomeBadge =({ outcome }: { outcome: DecisionOutcome }) => <Badge tone={OUTCOME[outcome].tone}>{t(OUTCOME[outcome].label)}</Badge>;
export const OUTCOME_OPTIONS = Object.entries(OUTCOME).map(([value, o]) => ({ value: value as DecisionOutcome, label: o.label }));

export const actionTone = (action?: string): Tone => (action === 'LONG' ? 'rise' : action === 'SHORT' ? 'fall' : action === 'CLOSE' ? 'accent' : 'neutral');

export function DecisionRow({ decision: d, selected, onSelect }: Readonly<{ decision: DecisionRecord; selected: boolean; onSelect(d: DecisionRecord): void }>) {
  return (
    <button
      type="button"
      data-testid="decision-row"
      onClick={() => onSelect(d)}
      className={cn('flex w-full flex-col gap-1 px-5 py-2.5 text-left transition-colors hover:bg-surface-2', selected && 'bg-surface-2')}
    >
      <span className="flex flex-wrap items-center gap-2">
        <span className="text-[13px] font-semibold">{d.agentName}</span>
        <span className="num text-xs text-ink-2">{d.symbol}</span>
        {d.decision && <Badge tone={actionTone(d.decision.action)}>{actionLabel(d.decision.action)}</Badge>}
        <OutcomeBadge outcome={d.outcome} />
        <span className="num ml-auto text-[11px] text-ink-3"><When ts={d.ts} /></span>
      </span>
      <span className="line-clamp-1 text-xs text-ink-3">{d.decision?.reason.replace(/^\[DEMO[^\]]*\]\s*/, '') ?? d.outcomeDetail ?? t('No decision')}</span>
    </button>
  );
}

export function DecisionList({ decisions, selected, onSelect, emptyText }: { decisions: DecisionRecord[]; selected?: string; onSelect(d: DecisionRecord): void; emptyText: string }) {
  if (decisions.length === 0) return <p className="px-5 py-8 text-center text-[13px] text-ink-3">{emptyText}</p>;
  return (
    <ul className="divide-y divide-line">
      {decisions.map((d) => <li key={d.id}><DecisionRow decision={d} selected={selected === d.id} onSelect={onSelect} /></li>)}
    </ul>
  );
}

export const Row = ({ label, children }: { label: string; children: React.ReactNode }) => (
  <div className="flex justify-between gap-4 py-1 text-[13px]">
    <span className="text-ink-3">{label}</span>
    <span className="num min-w-0 text-right break-words">{children}</span>
  </div>
);

/** What the model call behind a decision or a scan took. */
export const AiUse = ({ record: r }: { record: Pick<DecisionRecord, 'latencyMs' | 'inputTokens' | 'outputTokens' | 'estimatedCost'> }) => (
  <>
    <Row label={t('Latency')}>{r.latencyMs === null ? '–' : `${r.latencyMs} ms`}</Row>
    <Row label={t('Tokens in / out')}>{r.inputTokens ?? '–'} / {r.outputTokens ?? '–'}</Row>
    <Row label={t('Estimated cost')}>{r.estimatedCost === null ? t('Unknown (set prices in Settings)') : `$${r.estimatedCost}`}</Row>
  </>
);

/** The model's reply as it came, behind a button. */
export function RawResponse({ text }: Readonly<{ text: string | null }>) {
  const [shown, setShown] = useState(false);
  if (!text) return null;
  return (
    <section>
      <Button size="sm" variant="ghost" onClick={() => setShown(!shown)}>{shown ? t('Hide raw AI response') : t('Show raw AI response')}</Button>
      {shown && <pre className="num mt-2 max-h-56 overflow-auto rounded-md bg-surface-2 p-3 text-[11px] break-words whitespace-pre-wrap">{text}</pre>}
    </section>
  );
}

const protectionText = (p: Protection) =>
  `SL ${p.stopLoss ?? '–'} · TP ${p.takeProfit ?? '–'} · ${t('trailing {detail}', { detail: p.trailingStages?.length ? stagesText(p.trailingStages) : trailingText(p.trailingStop) })}`;

export function DecisionDetail({ decision: d }: { decision: DecisionRecord }) {
  const dateTime = useDateTime();
  const tick = usePriceTicks()(d.accountId, d.symbol);
  const ai = d.decision;
  return (
    <div className="space-y-4 p-5 pt-3" data-testid="decision-detail">
      <div className="flex flex-wrap items-center gap-2">
        {ai && <Badge tone={actionTone(ai.action)}>{actionLabel(ai.action)}</Badge>}
        <OutcomeBadge outcome={d.outcome} />
        <Badge tone={d.source === 'REPLAY' ? 'info' : 'accent'}>{d.source === 'REPLAY' ? t('Replay') : t('Live data')}</Badge>
        <VenueBadge venue={d.venue} />
        {d.isMock && <Badge tone="info">{t('Mock AI')}</Badge>}
      </div>

      <section>
        <Row label={t('Time')}>{dateTime(d.ts)}</Row>
        <Row label={t('Run by')}>{TRIGGERS[d.trigger] ? t(TRIGGERS[d.trigger]) : d.trigger}</Row>
        <Row label={t('Agent')}>{d.agentName}</Row>
        <Row label={t('Model')}>{d.model}</Row>
        <Row label={t('Symbol')}>{d.symbol} · {d.timeframe}</Row>
        {d.snapshot && <Row label={t('Bid / Ask')}>{price(d.snapshot.bid, d.symbol, tick)} / {price(d.snapshot.ask, d.symbol, tick)}</Row>}
        {d.snapshot && <Row label={t('Mark · funding')}>{price(d.snapshot.mark, d.symbol, tick)} · {d.snapshot.fundingRate ? pct(Number(d.snapshot.fundingRate) * 100, 4) : t('n/a')}</Row>}
        {d.indicators && <Row label="RSI · EMA20 · EMA50">{d.indicators.rsi14?.toFixed(1) ?? '–'} · {money(d.indicators.ema20)} · {money(d.indicators.ema50)}</Row>}
      </section>

      {d.ownerMessage !== undefined && (
        <section data-testid="decision-message">
          <h3 className="mb-1 text-xs font-semibold text-ink-2">{t('Your message')}</h3>
          <p className="rounded-md bg-accent-soft px-3 py-2 text-[13px] leading-relaxed">{d.ownerMessage}</p>
        </section>
      )}

      {d.pastTrades && (
        <section data-testid="decision-past-trades">
          <h3 className="mb-1 text-xs font-semibold text-ink-2">{t('Past trades the agent was shown')}</h3>
          <Row label={t('Closed trades in this pair')}>{d.pastTrades.closedTrades}</Row>
          {d.pastTrades.summary && <Row label={t('Win rate')}>{pct(d.pastTrades.summary.winRatePct, 0)}</Row>}
          {d.pastTrades.summary && <Row label={t('Result after fees')}>{d.pastTrades.summary.netPnl} USDT</Row>}
          {d.pastTrades.recent.map((trade, n) => (
            <Row key={n} label={`${actionLabel(trade.side)} · ${t('{count} min', { count: trade.minutesHeld })}`}>{trade.netPnl} USDT</Row>
          ))}
          <Row label={t('Estimated cost of a round trip')}>{pct(d.pastTrades.costs.roundTripCostPct, 2)}</Row>
        </section>
      )}

      {d.attempts?.map((attempt, n) => (
        <section key={n} data-testid="decision-attempt">
          <h3 className="mb-1 text-xs font-semibold text-ink-2">{t('Refused try {count}: asked again', { count: n + 1 })}</h3>
          <p className="rounded-md bg-surface-2 px-3 py-2 text-[13px] leading-relaxed">
            {attempt.decision ? `${actionLabel(attempt.decision.action)} ${attempt.decision.symbol}. ` : ''}
            {attempt.outcomeDetail ?? t(OUTCOME[attempt.outcome].label)}
          </p>
          <p className="mt-1 text-[11px] text-ink-3">{t('The model was shown this reason and decided again. What follows is its last try.')}</p>
        </section>
      ))}

      {ai && (
        <section>
          <h3 className="mb-1 text-xs font-semibold text-ink-2">{t('AI proposal')}</h3>
          <p className="rounded-md bg-surface-2 px-3 py-2 text-[13px] leading-relaxed">{ai.reason}</p>
          <p className="mt-1 text-[11px] text-ink-3">{t("The model's own explanation. It is unverified and does not show the trade is sound. DYOR.")}</p>
          <div className="mt-2">
            <Row label={t('Order')}>{t(ORDER_LABEL[ai.orderType])}{ai.entryPrice ? ` @ ${ai.entryPrice}` : ''}</Row>
            <Row label={t('Stop / Target')}>{ai.stopLoss ?? '–'} / {ai.takeProfit ?? '–'}</Row>
            {ai.trailingStop !== undefined && <Row label={t('Trailing stop')}>{ai.trailingStop === null ? t('Remove') : trailingText(ai.trailingStop)}</Row>}
            {ai.trailingStages && <Row label={t('Trailing stops')}>{aiStagesText(ai.trailingStages)}</Row>}
            <Row label={t('Confidence (uncalibrated)')}>{(ai.confidence * 100).toFixed(0)}%</Row>
          </div>
        </section>
      )}

      {d.news && (
        <section data-testid="decision-news">
          <h3 className="mb-1 text-xs font-semibold text-ink-2">{t('Headlines the AI saw ({length})', { length: d.news.length })}</h3>
          {d.newsError && <p className="mb-1 text-xs text-warn">{d.newsError}</p>}
          <ul className="space-y-1">
            {d.news.map((item) => (
              <li key={item.id} className="text-xs text-ink-2">
                <span className="text-ink-3">{item.source} · {dateTime(item.publishedAt)}</span>
                <span className="block">{item.title}</span>
              </li>
            ))}
          </ul>
          <p className="mt-1 text-[11px] text-ink-3">{t('Third-party text, unverified.')}</p>
        </section>
      )}

      {d.risk && (
        <section data-testid="risk-checks">
          <h3 className="mb-1 text-xs font-semibold text-ink-2">{d.risk.approved ? t('Risk engine: approved') : t('Risk engine: rejected')}</h3>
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
              <Row label={t('Sized quantity')}>{d.risk.sized.quantity}</Row>
              <Row label={t('Notional · margin')}>{money(d.risk.sized.notional)} · {money(d.risk.sized.margin)}</Row>
              {d.risk.sized.stopLoss && <Row label={t('Fixed stop')}>{d.risk.sized.stopLoss}</Row>}
              <Row label={t('Risk budget')}>{t('{riskAmount} USDT at {leverage}x', { riskAmount: money(d.risk.sized.riskAmount), leverage: d.risk.sized.leverage })}</Row>
            </div>
          )}
        </section>
      )}

      <section>
        <h3 className="mb-1 text-xs font-semibold text-ink-2">{t('Execution')}</h3>
        <Row label={t('Result')}>{d.outcomeDetail ?? t('No order placed')}</Row>
        {d.protectionBefore && <Row label={t('Protection before')}>{protectionText(d.protectionBefore)}</Row>}
        {d.protectionAfter && <Row label={t('Protection after')}>{protectionText(d.protectionAfter)}</Row>}
        <Row label={t('Order ID')}>{shortId(d.orderId)}</Row>
        <Row label={t('Fill IDs')}>{d.fillIds.length ? d.fillIds.map(shortId).join(', ') : '–'}</Row>
        <AiUse record={d} />
      </section>

      {d.validationError && <p className="rounded-md bg-down-soft px-3 py-2 text-[13px] text-down">{t('Rejected output: {validationError}', { validationError: d.validationError })}</p>}
      <RawResponse text={d.rawResponse} />
    </div>
  );
}
