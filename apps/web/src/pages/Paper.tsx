import { Plus, RotateCcw, Trash2, TriangleAlert, X } from 'lucide-react';
import { useCallback, useEffect, useReducer, useRef, useState, type ReactNode } from 'react';
import { INSTRUMENTS, type DataSource, type InstrumentSpecification, type Order, type OrderRequest, type OrderResult, type PendingInstrument, type PositionView, type SymbolId } from '@mochiprep/shared';
import { NewsPanel } from '@/components/NewsPanel';
import { TradingChart } from '@/components/TradingChart';
import { PageTitle } from '@/components/Shell';
import { SignalsCard } from '@/components/SignalsCard';
import { AccountPicker, OrdersTable, PositionsTable, useCurrentAccount } from '@/components/trading';
import { Button, Card, Dialog, EmptyState, Field, Input, Segmented, Select, Stat, StatStrip, Tabs } from '@/components/ui';
import { api, isNotDispatched } from '@/lib/api';
import { cn } from '@/lib/utils';
import { useMedia } from '@/lib/media';
import { isInteger, isString, oneOf, useRemembered } from '@/lib/remembered';
import { exchangeName, isLiveVenue, marketOf } from '@/lib/venue';
import { closingEffect, sideLabel } from '@/lib/effect';
import { directionTerm } from '@/lib/terms';
import { UNKNOWN_TICK, money, pnlClass, price, qty, signedMoney } from '@/lib/format';
import { attempt, firstPair, marketExchangeOf, useApp, useExchangeInstruments, usePageTab, usePairListsQuery, usePendingInstruments, useQuery, useQuote, useRecordedReplay, useReplayedExchanges, useReplayedSymbols, useSymbols, type AccountView } from '@/store';
import { msg, t, tc } from '@/lib/i18n';

/** What a new paper account trades against: live prices, the recorded replay of its exchange, or the synthetic tape. */
function replayDescription(source: DataSource, recorded: boolean, exchange: string): string {
  if (source === 'LIVE') return t('Trades against live {name} prices, simulated locally.', { name: exchangeName(exchange) });
  if (recorded) return t("Trades against the replay's recorded {name} bars, simulated locally.", { name: exchangeName(exchange) });
  return t('Trades against the synthetic replay tape.');
}

function CreateAccount() {
  const source = useApp((s) => s.source);
  const [open, setOpen] = useState(false);
  const [name, setName] = useState('');
  const [balance, setBalance] = useState('10000');
  const [picked, setPicked] = useState('okx');
  const [busy, setBusy] = useState(false);
  const { data: known, error: listsError, reload } = usePairListsQuery();
  const recorded = useRecordedReplay();
  const replayed = useReplayedExchanges();
  // Live data: every installed exchange. The replay: OKX, plus the exchanges whose pairs it plays now;
  // the synthetic tape is OKX's alone.
  const lists = (known ?? []).filter((l) => source === 'LIVE' || l.exchange === 'okx' || (recorded && replayed.includes(l.exchange)));
  // Until the exchanges are known an OKX account could be made by mistake, and never changed.
  // The synthetic tape is OKX's alone, so only it needs no list.
  const waiting = (source === 'LIVE' || recorded) && !known;
  const exchange = lists.some((l) => l.exchange === picked) ? picked : 'okx';
  const create = async () => {
    setBusy(true);
    const account = await attempt(() => api.post<AccountView>('/accounts', { name, source, initialBalance: balance, ...(exchange === 'okx' ? {} : { exchange }) }));
    setBusy(false);
    if (account) {
      await useApp.getState().refresh(['accounts']);
      useApp.getState().setAccountId(account.id);
      setOpen(false);
      setName('');
    }
  };
  return (
    <>
      <Button onClick={() => setOpen(true)}><Plus /> {t('New account')}</Button>
      <Dialog open={open} onOpenChange={setOpen} title={t('New paper account')} description={replayDescription(source, recorded, exchange)}>
        <div className="space-y-3">
          <Field label={t('Name')}><Input value={name} onChange={(e) => setName(e.target.value)} placeholder={t('My paper account')} /></Field>
          {lists.length > 1 && (
            <Field label={t('Exchange')} hint={t('Prices, pairs and contract rules come from this exchange. It cannot be changed later.')}>
              <Select value={exchange} onChange={(e) => setPicked(e.target.value)}>
                {lists.map((l) => <option key={l.exchange} value={l.exchange}>{l.name}</option>)}
              </Select>
            </Field>
          )}
          {waiting && listsError && (
            <p className="text-[13px] text-down" role="alert">
              {listsError} <Button size="sm" onClick={reload}>{t('Retry')}</Button>
            </p>
          )}
          <Field label={t('Starting balance (USDT)')}><Input inputMode="decimal" value={balance} onChange={(e) => setBalance(e.target.value)} /></Field>
        </div>
        <div className="mt-4 flex justify-end gap-2">
          <Button onClick={() => setOpen(false)}>{t('Cancel')}</Button>
          <Button variant="primary" disabled={busy || waiting || !name.trim()} onClick={create}>{t('Create')}</Button>
        </div>
      </Dialog>
    </>
  );
}

function ResetAccount({ account }: { account: AccountView }) {
  const [open, setOpen] = useState(false);
  const reset = async () => {
    await attempt(() => api.post(`/accounts/${account.id}/reset`));
    setOpen(false);
  };
  return (
    <>
      <Button variant="ghost" onClick={() => setOpen(true)}><RotateCcw /> {t('Reset')}</Button>
      <Dialog open={open} onOpenChange={setOpen} title={t('Reset {name}?', { name: account.name })} description={t("Deletes this account's orders, fills, positions, ledger, equity history and AI decisions, then restores {initialBalance} USDT. This cannot be undone.", { initialBalance: money(account.initialBalance) })}>
        <div className="flex justify-end gap-2">
          <Button onClick={() => setOpen(false)}>{t('Cancel')}</Button>
          <Button variant="danger" onClick={reset}>{t('Reset account')}</Button>
        </div>
      </Dialog>
    </>
  );
}

function DeleteAccount({ account }: Readonly<{ account: AccountView }>) {
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const remove = async () => {
    setBusy(true);
    // The server refuses while an agent trades this account; the toast says so and the dialog stays open.
    const done = await attempt(() => api.del(`/accounts/${account.id}`));
    setBusy(false);
    if (done === undefined) return;
    setOpen(false);
    // The picker falls back to the first account left.
    if (useApp.getState().accountId === account.id) useApp.getState().setAccountId(null);
  };
  return (
    <>
      <Button variant="ghost" onClick={() => setOpen(true)}><Trash2 /> {t('Delete')}</Button>
      <Dialog open={open} onOpenChange={setOpen} title={t('Delete {name}?', { name: account.name })} description={t("Deletes this account with its orders, fills, positions, ledger, equity history and AI decisions. This cannot be undone.")}>
        <div className="flex justify-end gap-2">
          <Button onClick={() => setOpen(false)}>{t('Cancel')}</Button>
          <Button variant="danger" disabled={busy} onClick={remove}>{t('Delete account')}</Button>
        </div>
      </Dialog>
    </>
  );
}

// The API's decimal rule needs a digit before the point, so `.5` is sent as `0.5`.
// The engine's order_unconfirmed reason (crates/mochi-exchange/src/engine/mod.rs): OKX had no
// record of the order yet, so the server keeps looking it up. A Rust test checks the two match.
const unconfirmedExpiry = (name: string) => `${name} has no record of this order yet; check its outcome in ${name}`;

// An order OKX acknowledged can also expire this way, so its exchange ID is not checked.
function isUnconfirmedExpiry(order: Order, name: string): boolean {
  return order.status === 'CANCELED' && order.rejectReason === unconfirmedExpiry(name);
}

function normalizeDecimal(value: string): string {
  const trimmed = value.trim();
  return trimmed.startsWith('.') ? `0${trimmed}` : trimmed;
}

// Mirrors the server's decimal string limit, applied after normalization.
const MAX_DECIMAL_LENGTH = 40;

function matchesStep(value: string, step: string): boolean {
  if (value.length > MAX_DECIMAL_LENGTH) return false;
  if (!/^(?:\d+(?:\.\d+)?|\.\d+)$/.test(value)) return false;
  // The instrument registry keeps the exchange's tick string, which may include an exponent.
  // Each part of the pattern has one way to match, so a long step string cannot backtrack.
  const parsedStep = /^\+?(\d+(?:\.\d*)?|\.\d+)(?:e([+-]?\d+))?$/i.exec(step);
  const stepExponent = Number(parsedStep?.[2] ?? 0);
  if (!parsedStep || Math.abs(stepExponent) > 100_000) return false;
  const [whole = '', fraction = ''] = value.split('.');
  const [stepWhole = '', stepFraction = ''] = parsedStep[1]!.split('.');
  const stepPrecision = stepFraction.length - stepExponent;
  const precision = Math.max(fraction.length, stepPrecision);
  const units = BigInt(whole + fraction.padEnd(precision, '0'));
  const increment = BigInt(stepWhole + stepFraction + '0'.repeat(precision - stepPrecision));
  return increment > 0n && units % increment === 0n;
}

type PendingReduction = {
  request: Readonly<OrderRequest>;
  lookupId?: string;
};

type OrderConfirmation = PendingReduction & {
  retry: boolean;
  /** The figures as they were at review, worded when shown: the language may change while the dialog is open. */
  summary?: () => [string, string][];
  /** This request's key was saved to localStorage before it was first sent. */
  durable?: boolean;
};

function parsePendingReduction(raw: string | null, accountId: string): PendingReduction | null {
  try {
    const stored = JSON.parse(raw ?? 'null') as PendingReduction | OrderRequest | null;
    if (!stored) return null;
    const request = 'request' in stored ? stored.request : stored;
    if (request?.accountId === accountId && request.reduceOnly === true
      && typeof request.clientOrderId === 'string' && request.clientOrderId.startsWith('ui:')
      && typeof request.positionId === 'string' && typeof request.symbol === 'string'
      && (request.side === 'BUY' || request.side === 'SELL') && typeof request.quantity === 'string'
      && isInteger(request.leverage) && request.stopLoss === null && request.takeProfit === null
      && ((request.type === 'MARKET' && request.price === null)
        || (request.type === 'LIMIT' && typeof request.price === 'string'))) {
      return { request, lookupId: 'lookupId' in stored && typeof stored.lookupId === 'string' ? stored.lookupId : undefined };
    }
  } catch {
    // Ignore invalid entries without losing other pending reductions.
  }
  return null;
}

const pendingReductionKey = (accountId: string) => `mochiprep.pending-reduction.${accountId}`;

function readPendingReductions(key: string, accountId: string): PendingReduction[] {
  const pending = new Map<string, PendingReduction>();
  const add = (raw: string | null) => {
    const value = parsePendingReduction(raw, accountId);
    if (value && (value.lookupId || !pending.get(value.request.clientOrderId)?.lookupId)) {
      pending.set(value.request.clientOrderId, value);
    }
  };
  for (const name of ['sessionStorage', 'localStorage'] as const) {
    try {
      const storage = window[name];
      add(storage.getItem(key));
      for (let i = 0; i < storage.length; i += 1) {
        const entry = storage.key(i);
        if (entry?.startsWith(`${key}/`)) add(storage.getItem(entry));
      }
    } catch {
      // The other storage may still be available.
    }
  }
  return [...pending.values()];
}

/** Saves (or clears) a pending reduction. Answers the store that holds it, or null. */
function persistPendingReduction(key: string, pending: PendingReduction, clear = false): 'localStorage' | 'sessionStorage' | null {
  const { request } = pending;
  const requestKey = `${key}/${request.clientOrderId}`;
  const saved = clear ? undefined : readPendingReductions(key, request.accountId)
    .find((item) => item.request.clientOrderId === request.clientOrderId);
  const entry = { request, lookupId: saved?.lookupId ?? pending.lookupId };
  let persisted: 'localStorage' | 'sessionStorage' | null = null;
  for (const name of ['localStorage', 'sessionStorage'] as const) {
    try {
      const storage = window[name];
      if (clear || persisted) {
        storage.removeItem(requestKey);
      } else {
        const current = parsePendingReduction(storage.getItem(requestKey), request.accountId);
        if (!current || (entry.lookupId && !current.lookupId)) {
          storage.setItem(requestKey, JSON.stringify(entry));
        }
        persisted = name;
      }
      // Remove matching legacy entries once per-request storage has succeeded.
      if (parsePendingReduction(storage.getItem(key), request.accountId)?.request.clientOrderId === request.clientOrderId) {
        storage.removeItem(key);
      }
    } catch {
      // The other store may still be available.
    }
  }
  return persisted;
}

/** The side of an order that reduces a position on `side`. */
function exitSide(side: PositionView['side']): 'BUY' | 'SELL' {
  return side === 'LONG' ? 'SELL' : 'BUY';
}

/** The largest multiple of the account's exchange's quantity step at or below `raw`. */
export function roundDownToStep(raw: number, quantityStep: string): number {
  const step = Number(quantityStep);
  return Number((Math.floor(raw / step + 1e-9) * step).toFixed(8));
}

const ORDER_TYPE: Record<OrderRequest['type'], string> = { MARKET: msg('Market'), LIMIT: msg('Limit') };
const typeText = (type: OrderRequest['type'], reduceOnly: boolean) => `${t(ORDER_TYPE[type])}${reduceOnly ? ` · ${t('reduce only')}` : ''}`;
const positionText = (side: PositionView['side']) => `${directionTerm(side)} · ${t('Isolated')}`;

type Specifications = Readonly<Record<SymbolId, InstrumentSpecification>>;

function reductionSummary(request: Readonly<OrderRequest>, specs: Specifications): [string, string][] {
  const currency = specs[request.symbol]?.baseCurrency;
  // A pending reduction is offered on any pair's ticket, so name its pair.
  const summary: [string, string][] = [
    [t('Symbol'), request.symbol],
    [t('Type'), typeText(request.type, true)],
    [t('Quantity'), currency ? `${request.quantity} ${currency}` : request.quantity],
    [t('Position'), positionText(request.side === 'SELL' ? 'LONG' : 'SHORT')],
  ];
  if (request.price != null) summary.push([t('Limit price'), request.price]);
  return summary;
}

/**
 * The ticket for the pair in view. `specs` are the account's own exchange's contract
 * specifications (the shared registry for paper and OKX), null while they load: a pair without
 * one gets no ticket, since sizing it with another exchange's step and minimum would be wrong.
 * `specsError` says why they could not be loaded, and `onRetrySpecs` loads them again. `pending`
 * are the pairs the exchange lists but has not reported leverage brackets for: one gets an
 * exit-only ticket with the server's text, since a held position there must still close.
 */
export function TradeTicket({ account, symbol, positions, specs, specsError, onRetrySpecs, pending }: Readonly<{ account: AccountView; symbol: SymbolId; positions: PositionView[]; specs: Specifications | null; specsError?: string | null; onRetrySpecs?(): void; pending?: Readonly<Record<SymbolId, PendingInstrument>> }>) {
  const instrument = specs?.[symbol];
  // An empty list is the registry not being known yet (the exchange has not connected), not a venue that lists nothing.
  const known = !!specs && Object.keys(specs).length > 0;
  if (specs && instrument) return <OrderTicket key={account.id} account={account} symbol={symbol} positions={positions} instrument={instrument} specs={specs} />;
  const waiting = pending?.[symbol];
  if (waiting) {
    return <OrderTicket key={account.id} account={account} symbol={symbol} positions={positions} instrument={waiting} specs={{ ...(specs ?? {}), [symbol]: waiting }} notTradable={waiting.notTradable} />;
  }
  const venueName = exchangeName(marketOf(account));
  if (!specs && specsError) {
    return (
      <Card className="p-4" data-testid="order-ticket-unlisted">
        <p role="alert" className="flex flex-wrap items-center gap-2 text-sm text-down">
          {t("{venueName}'s contract specifications could not be loaded: {specsError}", { venueName, specsError })}
          {onRetrySpecs && <Button size="sm" onClick={onRetrySpecs}>{t('Retry')}</Button>}
        </p>
      </Card>
    );
  }
  return (
    <Card className="p-4" data-testid="order-ticket-unlisted">
      <p role="status" className="text-sm text-ink-2">
        {known
          ? t('{symbol} is not listed on {venueName}. Pick another pair to trade.', { symbol, venueName })
          : t("{venueName}'s contract specifications are not known yet: still loading, or empty until {venueName} has answered. There is no ticket until they are.", { venueName })}
      </p>
    </Card>
  );
}

/** `notTradable` makes the ticket exit-only: the pair cannot open a position, so only a reduce-only order is offered, with that text. */
function OrderTicket({ account, symbol, positions, instrument, specs, notTradable }: Readonly<{ account: AccountView; symbol: SymbolId; positions: PositionView[]; instrument: InstrumentSpecification; specs: Specifications; notTradable?: string }>) {
  const quote = useQuote(account.source, symbol, marketExchangeOf(account));
  const venueName = exchangeName(marketOf(account));
  const [side, setSide] = useRemembered<'BUY' | 'SELL'>(`ticket.${account.id}.side`, 'BUY', oneOf(['BUY', 'SELL'] as const));
  const [type, setType] = useRemembered<'MARKET' | 'LIMIT'>(`ticket.${account.id}.type`, 'MARKET', oneOf(['MARKET', 'LIMIT'] as const));
  const [mode, setMode] = useRemembered<'QTY' | 'MARGIN'>(`ticket.${account.id}.mode`, 'MARGIN', oneOf(['QTY', 'MARGIN'] as const));
  const [amount, setAmount] = useState(() => mode === 'MARGIN' && !isLiveVenue(account.venue) ? '500' : '');
  const [limit, setLimit] = useState('');
  const [leverage, setLeverage] = useRemembered(`ticket.${account.id}.leverage`, 3, (v): v is number => isInteger(v) && v >= 1 && v <= 20);
  const [stop, setStop] = useState('');
  const [target, setTarget] = useState('');
  const [reduceOnlyPicked, setReduceOnly] = useState(false);
  // An entry on a pair that cannot open one is refused by the server; exits stay possible.
  const exitOnly = notTradable !== undefined;
  const reduceOnly = exitOnly || reduceOnlyPicked;
  const [positionId, setPositionId] = useState('');
  const [reduceQuantity, setReduceQuantity] = useState('');
  const exchange = account.venue !== 'PAPER';
  const pendingKey = pendingReductionKey(account.id);
  const [pendingReductions, setPendingReductions] = useState(() =>
    exchange ? readPendingReductions(pendingKey, account.id) : []);
  const [confirmation, setConfirmation] = useState<OrderConfirmation | null>(() => {
    const [pending] = pendingReductions;
    return pending ? { ...pending, retry: true } : null;
  });
  const [dialogOpen, setDialogOpen] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (!exchange) return;
    const updateFromOtherWindow = (event: StorageEvent) => {
      if (event.key && event.key !== pendingKey && !event.key.startsWith(`${pendingKey}/`)) return;
      const pending = readPendingReductions(pendingKey, account.id);
      setPendingReductions(pending);
      setConfirmation((current) => {
        if (submitting || (current && (!current.retry || dialogOpen))) return current;
        const next = pending.find((item) => item.request.clientOrderId === current?.request.clientOrderId) ?? pending[0];
        return next ? { ...next, retry: true } : null;
      });
    };
    window.addEventListener('storage', updateFromOtherWindow);
    return () => window.removeEventListener('storage', updateFromOtherWindow);
  }, [account.id, dialogOpen, exchange, pendingKey, submitting]);

  const boundReduction = exchange && reduceOnly;
  const reductionLimit = boundReduction && type === 'LIMIT';
  const reducible = positions.filter((position) => position.accountId === account.id && position.symbol === symbol && position.closeSupported === true);
  const selected = reducible.find((position) => position.id === positionId);
  const orderSide = boundReduction && selected ? exitSide(selected.side) : side;
  const changeReduceOnly = (enabled: boolean) => {
    setReduceOnly(enabled);
    if (enabled && exchange) setPositionId(reducible.length === 1 ? reducible[0]!.id : '');
  };
  const limitPrice = reductionLimit ? normalizeDecimal(limit) : limit;
  const quoted = orderSide === 'BUY' ? quote?.ask : quote?.bid;
  const reference = type === 'LIMIT' ? Number(limitPrice) : Number(quoted);
  const rawQty = mode === 'QTY' ? Number(amount) : (Number(amount) * leverage) / (reference || Infinity);
  const quantity = boundReduction ? Number(reduceQuantity) : roundDownToStep(rawQty, instrument.quantityStep);
  const notional = quantity * reference;
  const margin = notional / leverage;
  const feeRate = Number(type === 'LIMIT' ? account.config.makerFeeRate : account.config.takerFeeRate);
  const fee = notional * feeRate;
  const mmr = Number(instrument.maintenanceMarginRate);
  const liq = side === 'BUY' ? reference * (1 - 1 / leverage + mmr) : reference * (1 + 1 / leverage - mmr);
  const reductionSize = normalizeDecimal(reduceQuantity);
  const validStep = !boundReduction || matchesStep(reductionSize, instrument.quantityStep);
  const invalidLimitTick = reductionLimit && !!limitPrice && !matchesStep(limitPrice, instrument.priceTick);
  const valid = Number.isFinite(quantity) && quantity >= Number(instrument.minQuantity)
    && (boundReduction
      ? !!selected && quantity <= Number(selected.quantity)
        && validStep && (type === 'MARKET' || (Number.isFinite(reference) && reference > 0 && !invalidLimitTick))
      : reference > 0 && !!quote);
  const displayedQuantity = boundReduction ? reductionSize : qty(quantity);
  const canConfirm = confirmation !== null && !submitting && (confirmation.retry || (
    valid && confirmation.request.symbol === symbol && (!boundReduction || confirmation.request.positionId === selected?.id)
  ));

  // An exchange account takes no entry against a position it holds, so only a paper order can close one unasked.
  const held = exchange ? undefined : positions.find((position) => position.accountId === account.id && position.symbol === symbol);
  const reviewLabel = () => {
    if (confirmation?.retry) return t('Review pending reduction');
    if (boundReduction) return t('Review reduction');
    const closes = valid && closingEffect({ side, quantity, reduceOnly }, held);
    if (closes) return t('Review {action}', { action: sideLabel(side, closes) });
    return side === 'BUY' ? t('Review {long}') : t('Review {short}');
  };
  const dialogTitle = () => {
    const pair = { symbol: confirmation?.request.symbol ?? symbol };
    if (confirmation?.request.positionId) return confirmation.retry ? t('Pending reduction {symbol}', pair) : t('Confirm reduction {symbol}', pair);
    const closes = confirmation && closingEffect(confirmation.request, held);
    if (closes) return t('Confirm {action} {symbol}', { ...pair, action: sideLabel(confirmation.request.side, closes) });
    return confirmation?.request.side === 'BUY' ? t('Confirm {long} {symbol}', pair) : t('Confirm {short} {symbol}', pair);
  };
  const submitLabel = () => {
    if (submitting) return t('Submitting…');
    if (confirmation?.lookupId) return t('Check order status');
    if (confirmation?.retry) return t('Retry reduction');
    return isLiveVenue(account.venue) ? t('Place real order') : t('Place order');
  };

  const refreshPendingReductions = () => {
    const pending = exchange ? readPendingReductions(pendingKey, account.id) : [];
    setPendingReductions(pending);
    return pending;
  };

  const review = () => {
    const [pending] = refreshPendingReductions();
    if (!confirmation?.retry && pending) {
      setConfirmation({ ...pending, retry: true });
    } else if (!confirmation?.retry) {
      setConfirmation({
        request: {
          accountId: account.id,
          clientOrderId: `ui:${crypto.randomUUID()}`,
          ...(boundReduction && selected ? { positionId: selected.id } : {}),
          symbol,
          side: orderSide,
          type,
          quantity: boundReduction ? reductionSize : String(quantity),
          price: type === 'LIMIT' ? limitPrice : null,
          leverage,
          reduceOnly,
          stopLoss: !reduceOnly && stop.trim() ? stop.trim() : null,
          takeProfit: !reduceOnly && target.trim() ? target.trim() : null,
        },
        retry: false,
        summary: () => [
          [t('Symbol'), symbol],
          [t('Type'), typeText(type, reduceOnly)],
          [t('Quantity'), `${displayedQuantity} ${instrument.baseCurrency}`],
          ...(boundReduction && selected ? [[t('Position'), positionText(selected.side)] as [string, string]] : []),
          [reductionLimit ? t('Limit price') : t('Reference price'), reductionLimit ? limitPrice : price(reference, symbol, instrument.priceTick)],
          [t('Notional'), `${money(notional)} USDT`],
          [t('Margin'), reduceOnly ? '–' : t('{amount} USDT at {leverage}x', { amount: money(margin), leverage })],
          [t('Estimated fee'), `${money(fee, 4)} USDT`],
          [t('Estimated liquidation'), reduceOnly ? '–' : price(liq, symbol, instrument.priceTick)],
          [t('Stop / Target'), reduceOnly ? '–' : `${stop || '–'} / ${target || '–'}`],
        ],
      });
    }
    setDialogOpen(true);
  };

  const closeDialog = () => {
    if (submitting) return;
    setDialogOpen(false);
    if (!confirmation?.retry) setConfirmation(null);
  };

  const finishConfirmation = () => {
    const [next] = refreshPendingReductions();
    setConfirmation(next ? { ...next, retry: true } : null);
    setDialogOpen(false);
  };

  const discardRetry = () => {
    if (!confirmation?.retry || submitting) return;
    persistPendingReduction(pendingKey, confirmation, true);
    finishConfirmation();
  };

  const submit = async () => {
    if (!confirmation || !canConfirm) return;
    const { request } = confirmation;
    let { lookupId } = confirmation;
    const selectedReduction = request.positionId !== undefined;
    if (selectedReduction && !lookupId) {
      lookupId = readPendingReductions(pendingKey, account.id)
        .find((item) => item.request.clientOrderId === request.clientOrderId)?.lookupId;
    }
    // Persist before sending so a reload or a new tab can use the same idempotency key.
    // Session storage ends with its tab, so it cannot recover a lost answer from another one.
    // A retry of a request saved before it was sent reuses its key, so it may still be
    // sent even if storage became unavailable since.
    const stored = selectedReduction && (confirmation.durable === true
      || readPendingReductions(pendingKey, account.id)
        .some((item) => item.request.clientOrderId === request.clientOrderId));
    let durable = confirmation.durable === true;
    if (selectedReduction && !lookupId && !stored) {
      durable = persistPendingReduction(pendingKey, { request }) === 'localStorage';
      if (!durable) {
        // Only the entry this attempt just wrote is removed: nothing was sent under it.
        persistPendingReduction(pendingKey, { request }, true);
        useApp.getState().toast('error', t('Browser storage is required to confirm this reduction.'));
        return;
      }
    }
    setSubmitting(true);
    let notDispatched = false;
    const result = await attempt(async () => {
      try {
        const order = lookupId
          ? await api.get<Order>(`/orders/${encodeURIComponent(lookupId)}`)
          : (await api.post<OrderResult>('/orders', request))?.order;
        if (!order?.status || (selectedReduction && order.clientOrderId !== request.clientOrderId)) {
          throw new Error(t('The order response was incomplete.'));
        }
        return order;
      } catch (error) {
        notDispatched = !lookupId && isNotDispatched(error);
        throw error;
      }
    });
    setSubmitting(false);
    // Refused before reaching OKX: drop the key and let the user correct the ticket.
    if (selectedReduction && notDispatched) {
      persistPendingReduction(pendingKey, confirmation, true);
      finishConfirmation();
      return;
    }
    // An open order without an exchange ID may still have reached OKX, and a local expiry
    // is not an OKX cancellation: the server keeps looking it up.
    if (selectedReduction && (!result || (result.status === 'OPEN' && !result.exchangeOrderId) || isUnconfirmedExpiry(result, venueName))) {
      const pending = { request, lookupId: result?.id ?? lookupId };
      if (result) persistPendingReduction(pendingKey, pending);
      const saved = refreshPendingReductions()
        .find((item) => item.request.clientOrderId === request.clientOrderId);
      setConfirmation({ ...pending, lookupId: saved?.lookupId ?? pending.lookupId, retry: true, durable: durable || stored || undefined });
      return;
    }
    if (selectedReduction) persistPendingReduction(pendingKey, confirmation, true);
    finishConfirmation();
    if (result) {
      const order = result;
      const toast = useApp.getState().toast;
      if (order.status === 'REJECTED') toast('error', t('Order rejected: {rejectReason}', { rejectReason: order.rejectReason }));
      else if (order.status === 'CANCELED') toast('info', t('Order canceled'));
      else toast('info', order.status === 'FILLED' ? t('Filled {quantity} @ {avgFillPrice}', { quantity: order.quantity, avgFillPrice: order.avgFillPrice }) : t('Limit order is resting'));
      if (order.status === 'FILLED') useApp.setState({ lastFillAt: Date.now() });
    }
  };

  return (
    <Card className="space-y-3 p-4" data-testid="order-ticket">
      {exitOnly && <p role="status" className="text-xs text-warn" data-testid="ticket-not-tradable">{notTradable} {t('Only reduce-only exits are offered. No price data until {venueName} reports the leverage brackets.', { venueName })}</p>}
      {!boundReduction && <div className="grid grid-cols-2 gap-1 rounded-md bg-surface-2 p-1">
        <Button size="sm" variant={side === 'BUY' ? 'long' : 'ghost'} aria-pressed={side === 'BUY'} onClick={() => setSide('BUY')}>{directionTerm('LONG')}</Button>
        <Button size="sm" variant={side === 'SELL' ? 'short' : 'ghost'} aria-pressed={side === 'SELL'} onClick={() => setSide('SELL')}>{directionTerm('SHORT')}</Button>
      </div>}
      <div className="flex items-center justify-between gap-2">
        <Segmented label={t('Order type')} value={type} onChange={setType} options={[{ value: 'MARKET', label: t('Market') }, { value: 'LIMIT', label: t('Limit') }]} />
        {!boundReduction && <Segmented label={t('Size unit')} value={mode} onChange={setMode} options={[{ value: 'MARGIN', label: t('Margin') }, { value: 'QTY', label: t('Quantity') }]} />}
      </div>
      {type === 'LIMIT' && (
        <Field label={t('Limit price')}>
          <Input inputMode="decimal" aria-label={t('Limit price')} aria-invalid={invalidLimitTick || undefined} value={limit} onChange={(e) => setLimit(e.target.value)} placeholder={quote?.last} />
          {invalidLimitTick && <span className="mt-1 block text-xs text-warn">{t('Limit price must be a multiple of {priceTick} {quoteCurrency}.', { priceTick: instrument.priceTick, quoteCurrency: instrument.quoteCurrency })}</span>}
        </Field>
      )}
      {boundReduction && (
        <Field label={t('Position to reduce')}>
          <Select aria-label={t('Position to reduce')} value={selected ? positionId : ''} onChange={(e) => setPositionId(e.target.value)}>
            <option value="">{reducible.length ? t('Select a position') : t('No isolated position for this symbol')}</option>
            {reducible.map((position) => (
              <option key={position.id} value={position.id}>{`${directionTerm(position.side)} · ${position.quantity} ${instrument.baseCurrency} · ${t('Isolated')}`}</option>
            ))}
          </Select>
        </Field>
      )}
      <Field label={!boundReduction && mode === 'MARGIN' ? t('Margin (USDT)') : t('Quantity ({baseCurrency})', { baseCurrency: instrument.baseCurrency })}>
        <Input inputMode="decimal" aria-label={t('Order size')} value={boundReduction ? reduceQuantity : amount} onChange={(e) => (boundReduction ? setReduceQuantity : setAmount)(e.target.value)} />
      </Field>
      {boundReduction && reductionSize && !validStep && (
        <p className="text-xs text-warn">{t('Enter a multiple of {quantityStep} {baseCurrency}.', { quantityStep: instrument.quantityStep, baseCurrency: instrument.baseCurrency })}</p>
      )}
      {!boundReduction && <Field label={t('Leverage: {leverage}x', { leverage })}>
        <input aria-label={t('Leverage')} type="range" min={1} max={20} value={leverage} onChange={(e) => setLeverage(Number(e.target.value))} className="w-full accent-[var(--accent)]" />
      </Field>}
      {!reduceOnly && (
        <div className="grid grid-cols-2 gap-2">
          {/* The server refuses an exchange entry without a stop, on demo and real accounts alike. */}
          <Field label={t('Stop loss')}><Input inputMode="decimal" value={stop} onChange={(e) => setStop(e.target.value)} placeholder={exchange ? t('Required') : t('Optional')} /></Field>
          <Field label={t('Take profit')}><Input inputMode="decimal" value={target} onChange={(e) => setTarget(e.target.value)} placeholder={t('Optional')} /></Field>
        </div>
      )}
      <label className="flex items-center gap-2 text-xs text-ink-2">
        <input type="checkbox" checked={reduceOnly} disabled={exitOnly} onChange={(e) => changeReduceOnly(e.target.checked)} className="accent-[var(--accent)]" /> {t('Reduce only')}
      </label>
      <div className="space-y-0.5 rounded-md bg-surface-2 p-2.5 text-xs">
        <div className="flex justify-between"><span className="text-ink-3">{t('Quantity')}</span><span className="num">{valid ? `${displayedQuantity} ${instrument.baseCurrency}` : '–'}</span></div>
        <div className="flex justify-between"><span className="text-ink-3">{t('Notional')}</span><span className="num">{valid ? money(notional) : '–'}</span></div>
        <div className="flex justify-between"><span className="text-ink-3">{tc('balance', 'Available')}</span><span className="num">{money(account.balance.availableBalance)}</span></div>
      </div>
      <Button className="w-full" size="lg" variant={(confirmation?.request.side ?? orderSide) === 'BUY' ? 'long' : 'short'} disabled={!confirmation?.retry && !valid} onClick={review}>
        {reviewLabel()}
      </Button>
      <Dialog
        open={dialogOpen}
        onOpenChange={(open) => !open && closeDialog()}
        title={dialogTitle()}
        description={account.venue === 'PAPER' ? t('Simulated order. Estimates only: the engine fills against the live quote, with spread and slippage.') : t('Sent to {venueName}. Estimates only: the exchange decides the fill.', { venueName })}
      >
        {isLiveVenue(account.venue) && (
          <p className="mb-3 rounded-md bg-down-soft px-3 py-2 text-[13px] font-semibold text-down" data-testid="real-order-warning">
            {t('This is a real order with real money. It cannot be undone.')}
          </p>
        )}
        {confirmation?.retry && (
          <p role="status" className="mb-3 text-sm text-warn">{confirmation.lookupId
            ? t('{venueName} has yet to confirm this order. Check its status or review History > Order history before discarding it.', { venueName })
            : t('The order outcome is unclear. Retry with the same order ID, or check History > Order history before discarding the retry.')}</p>
        )}
        {confirmation?.retry && pendingReductions.length > 1 && (
          <Field label={t('Pending reduction')}>
            <Select
              aria-label={t('Pending reduction')}
              disabled={submitting}
              value={confirmation.request.clientOrderId}
              onChange={(event) => {
                const pending = pendingReductions.find((item) => item.request.clientOrderId === event.target.value);
                if (pending) setConfirmation({ ...pending, retry: true });
              }}
            >
              {pendingReductions.map(({ request }) => (
                <option key={request.clientOrderId} value={request.clientOrderId}>
                  {request.symbol} · {t(ORDER_TYPE[request.type])} · {request.quantity}{request.price ? ` @ ${request.price}` : ''}
                </option>
              ))}
            </Select>
          </Field>
        )}
        <dl className="num space-y-1 text-[13px]">
          {confirmation && (confirmation.summary?.() ?? reductionSummary(confirmation.request, specs)).map(([k, v]) => (
            <div key={k} className="flex justify-between gap-4"><dt className="text-ink-3">{k}</dt><dd>{v}</dd></div>
          ))}
        </dl>
        <div className="mt-4 flex justify-end gap-2">
          {confirmation?.retry
            ? <Button disabled={submitting} onClick={discardRetry}>{t('Discard retry')}</Button>
            : <Button disabled={submitting} onClick={closeDialog}>{t('Cancel')}</Button>}
          <Button variant={confirmation?.request.side === 'BUY' ? 'long' : 'short'} disabled={!canConfirm} onClick={submit}>
            {submitLabel()}
          </Button>
        </div>
      </Dialog>
    </Card>
  );
}

/** Everything on the page around `element`, except the messages, which stay readable over a sheet. */
function pageBehind(element: HTMLElement): HTMLElement[] {
  const around: HTMLElement[] = [];
  for (let at = element; at.parentElement && at !== document.body; at = at.parentElement) {
    for (const other of at.parentElement.children) {
      if (other !== at && other instanceof HTMLElement && !other.inert && other.getAttribute('role') !== 'status') around.push(other);
    }
  }
  return around;
}

/**
 * The ticket beside the chart, or (`sheet`) one that comes up from the bottom of a narrow window.
 * It is one element that only changes its looks, never a second ticket: a ticket taken away while
 * the window turns or the sheet closes would lose what was typed, and its hold on an order being sent.
 */
function TicketPanel({ sheet, open, onClose, title, children }: Readonly<{ sheet: boolean; open: boolean; onClose(): void; title: string; children: ReactNode }>) {
  const panel = useRef<HTMLDivElement>(null);
  const shown = sheet && open;
  useEffect(() => {
    if (!shown) return;
    const opener = document.activeElement;
    const covered = panel.current ? pageBehind(panel.current.parentElement!) : [];
    for (const element of covered) element.inert = true;
    panel.current?.focus();
    // The confirmation dialog above handles its own Escape first and marks it handled.
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (event.key === 'Escape') onClose();
      const at = document.activeElement;
      // Tab goes round inside the sheet: the page behind it is covered.
      if (event.key !== 'Tab' || !panel.current?.contains(at)) return;
      const stops = panel.current.querySelectorAll<HTMLElement>('button:enabled, input:enabled, select:enabled');
      const last = stops[stops.length - 1];
      const target = event.shiftKey ? (at === stops[0] || at === panel.current) && last : at === last && stops[0];
      if (!target) return;
      event.preventDefault();
      target.focus();
    };
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('keydown', onKey);
      for (const element of covered) element.inert = false;
      if (opener instanceof HTMLElement) opener.focus();
    };
  }, [shown, onClose]);
  return (
    <div className={cn(sheet && !open && 'hidden')}>
      {shown && <div className="fixed inset-0 z-30 bg-black/60" onClick={onClose} aria-hidden />}
      <div
        ref={panel}
        tabIndex={-1}
        role={shown ? 'dialog' : undefined}
        aria-modal={shown || undefined}
        aria-label={shown ? title : undefined}
        className={cn('outline-none', sheet && 'fixed inset-x-0 bottom-0 z-30 max-h-[88dvh] overflow-y-auto overscroll-contain rounded-t-[var(--radius-card)] border-t border-line bg-surface p-4')}
      >
        {sheet && (
          <div className="mb-3 flex items-center justify-between gap-3">
            <h2 className="text-base font-semibold">{title}</h2>
            <Button variant="ghost" size="icon" aria-label={t('Close')} onClick={onClose}><X /></Button>
          </div>
        )}
        <div>{children}</div>
      </div>
    </div>
  );
}

export function PaperPage() {
  const account = useCurrentAccount();
  const source = useApp((s) => s.source);
  // Beside the chart there is no room for the ticket below this width; a button opens it instead.
  const wide = useMedia('(min-width: 1024px)');
  const [ticketOpen, setTicketOpen] = useState(false);
  const closeTicket = useCallback(() => setTicketOpen(false), []);
  // Another window may save or settle a pending reduction, which the button on a phone names.
  const [, storageChanged] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    window.addEventListener('storage', storageChanged);
    return () => window.removeEventListener('storage', storageChanged);
  }, []);
  // A sheet left open while the window widened must not come back by itself when it narrows.
  if (wide && ticketOpen) setTicketOpen(false);
  const marketExchange = marketExchangeOf(account);
  // A Bybit account offers only what Bybit lists, sized with Bybit's own specifications.
  const { specs: exchangeSpecs, error: specsError, reload: reloadSpecs } = useExchangeInstruments(marketExchange);
  // Pairs waiting for their brackets are listed too, so a position held on one can be exited.
  const { pending, error: pendingError, reload: reloadPending } = usePendingInstruments(marketExchange);
  const sharedSymbols = useSymbols();
  // A replay account on another exchange trades the pairs the replay plays there, not all it lists.
  const replayed = useReplayedSymbols(marketExchange);
  const specs = marketExchange ? exchangeSpecs : INSTRUMENTS;
  const listed = replayed ?? (exchangeSpecs ? Object.keys(exchangeSpecs) : [firstPair(sharedSymbols)]);
  const symbols = marketExchange ? [...new Set([...listed, ...(replayed ? [] : Object.keys(pending))])] : sharedSymbols;
  // A remembered pair that was removed since falls back to BTC, or to the first pair without it.
  const [picked, setSymbol] = useRemembered<SymbolId>('trading.symbol', 'BTCUSDT', isString);
  const symbol = symbols.includes(picked) ? picked : firstPair(symbols);
  const [tabInView, setTab] = usePageTab('trading', 'positions');
  const quote = useQuote(source, symbol, marketExchange);
  const id = account?.id;

  const { data: positions } = useQuery(() => (id ? api.get<PositionView[]>(`/accounts/${id}/positions`) : Promise.resolve([])), [id], ['positions']);
  const { data: orders } = useQuery(() => (id ? api.get<Order[]>(`/accounts/${id}/orders?limit=200`) : Promise.resolve([])), [id], ['orders']);

  const open = (orders ?? []).filter((o) => o.status === 'OPEN');
  const actions = (
    <div className="flex flex-wrap items-center gap-2">
      <AccountPicker />
      <CreateAccount />
      {/* Keyed, so an open confirmation closes when the account in view changes, as when another window deletes it. */}
      {account?.venue === 'PAPER' && <ResetAccount key={`reset-${account.id}`} account={account} />}
      {account?.venue === 'PAPER' && <DeleteAccount key={`delete-${account.id}`} account={account} />}
    </div>
  );
  const tick = specs?.[symbol]?.priceTick ?? pending[symbol]?.priceTick ?? (marketExchange ? UNKNOWN_TICK : undefined);
  const real = !!account && isLiveVenue(account.venue);
  const chart = <TradingChart symbol={symbol} symbols={symbols} onSymbol={setSymbol} quote={quote} tick={tick} accountId={id} venue={account?.venue} marketExchange={marketExchange} />;

  if (!account) {
    return (
      <>
        <PageTitle title={t('Trading')} action={actions} />
        <div className="space-y-3">
          <EmptyState
            title={source === 'LIVE' ? t('No live-data account yet') : t('No replay account yet')}
            detail={t('Use New account above. A paper account starts with simulated USDT; nothing reaches an exchange.')}
          />
          {chart}
          {source === 'LIVE' && <Card><NewsPanel symbol={symbol} exchange={marketExchange} /></Card>}
        </div>
      </>
    );
  }

  const b = account.balance;
  const exchange = account.venue !== 'PAPER';
  const venueName = exchangeName(marketOf(account));
  // The replay has no news: today's headlines do not belong to its dates.
  const tab = source !== 'LIVE' && tabInView === 'news' ? 'positions' : tabInView;
  // A closed ticket would hide an exit whose outcome is unknown, so the button says so instead.
  const unresolved = !wide && exchange && readPendingReductions(pendingReductionKey(account.id), account.id).length > 0;
  const ticket = (
    <div className="flex flex-col gap-3">
      {marketExchange && pendingError && (
        <p role="alert" className="flex flex-wrap items-center gap-2 text-sm text-down" data-testid="pending-instruments-error">
          {t('Pairs waiting for their leverage brackets could not be loaded, so an exit on one may be missing: {pendingError}', { pendingError })}
          <Button size="sm" onClick={reloadPending}>{t('Retry')}</Button>
        </p>
      )}
      <TradeTicket account={account} symbol={symbol} positions={positions ?? []} specs={specs} specsError={marketExchange ? specsError : null} onRetrySpecs={() => { reloadSpecs(); reloadPending(); }} pending={pending} />
    </div>
  );
  let title = t('Paper Trading');
  if (exchange) title = t('{venueName} Trading', { venueName });
  else if (marketExchange) title = t('Paper Trading on {venueName} prices', { venueName });
  return (
    <>
      <PageTitle
        title={title}
        description={exchange ? t('Orders on this account go to {venueName}. Balances and positions come from the exchange.', { venueName }) : t('Everything here is simulated locally. No order on this account reaches an exchange.')}
        action={actions}
      />
      {real && (
        <div className="mb-3 flex items-center gap-2 rounded-md bg-down-soft px-4 py-2.5 text-[13px] font-semibold text-down" data-testid="real-money-banner">
          <TriangleAlert className="size-4 shrink-0" />
          {t('Real money. Orders here, and from any agent on this account, are placed on your {venueName} account.', { venueName })}
        </div>
      )}
      <div className="mb-3 empty:hidden"><SignalsCard /></div>
      <StatStrip className="mb-3">
        <Stat label={t('Equity')} value={<span data-testid="account-equity">{money(b.equity)}</span>} />
        <Stat label={t('Wallet')} value={money(b.walletBalance)} />
        <Stat label={tc('balance', 'Available')} value={money(b.availableBalance)} sub={Number(b.orderMargin) > 0 ? t('{amount} held by orders', { amount: money(b.orderMargin) }) : undefined} />
        <Stat label={t('Used margin')} value={money(b.usedMargin)} />
        <Stat label={t('Realized · Unrealized')} value={<span className="text-sm whitespace-normal"><span className={pnlClass(b.realizedPnl)}>{signedMoney(b.realizedPnl)}</span> · <span className={pnlClass(b.unrealizedPnl)}>{signedMoney(b.unrealizedPnl)}</span></span>} />
        <Stat label={t('Fees · Funding')} value={<span className="text-sm whitespace-normal">{money(b.feesPaid)} · {signedMoney(Number(b.fundingPaid) * -1)}</span>} sub={t('Funding: + received, − paid')} />
      </StatStrip>
      <div className="grid gap-3 lg:grid-cols-[minmax(0,1fr)_300px] xl:grid-cols-[minmax(0,1fr)_320px]">
        {chart}
        <TicketPanel sheet={!wide} open={ticketOpen} onClose={closeTicket} title={t('Order on {symbol}', { symbol })}>{ticket}</TicketPanel>
      </div>
      <Card className="mt-3">
        <Tabs
          value={tab}
          onChange={setTab}
          tabs={[
            { id: 'positions', label: t('Positions ({count})', { count: positions?.length ?? 0 }) },
            { id: 'orders', label: t('Pending orders ({count})', { count: open.length }) },
            ...(source === 'LIVE' ? [{ id: 'news', label: t('News') }] : []),
          ]}
        >
          {tab === 'positions' && <PositionsTable positions={positions ?? []} editable={!exchange} />}
          {tab === 'orders' && <OrdersTable orders={open} exchange={exchange} cancellable emptyText={t('No pending orders.')} />}
          {tab === 'news' && <NewsPanel symbol={symbol} exchange={marketExchange} />}
        </Tabs>
      </Card>
      {!wide && (
        <div className="sticky bottom-0 z-10 mt-3 pb-1">
          <Button variant="primary" className="w-full" onClick={() => setTicketOpen(true)} data-testid="open-ticket">{unresolved ? t('Review pending reduction') : t('Place an order')}</Button>
        </div>
      )}
    </>
  );
}
