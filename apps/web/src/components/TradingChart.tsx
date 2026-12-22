import { useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { TIMEFRAME_MS, TIMEFRAMES, type AccountVenue, type Candle, type Quote, type SymbolId, type Timeframe } from '@mochiprep/shared';
import { ChartTradeSummary, MarketChart } from '@/components/charts';
import { VenueBadge } from '@/components/trading';
import { useCandles } from '@/components/useCandles';
import { useTradeOverlay } from '@/components/useTradeOverlay';
import { Badge, Card, Segmented, Select } from '@/components/ui';
import { pct, pnlClass, price } from '@/lib/format';
import { assetKindLabel, groupByKind } from '@/lib/assets';
import { exchangeName } from '@/lib/venue';
import { t } from '@/lib/i18n';
import { isBoolean, oneOf, useRemembered } from '@/lib/remembered';
import { useApp, useAssetKinds, useDateTime, useRecordedReplay } from '@/store';

const DAY_MS = 86_400_000;

/** The change over a day, or null when the bars loaded do not reach back that far. */
export function dayChangePct(candles: Candle[], last: string | undefined, timeframe: Timeframe): number | null {
  const first = candles[candles.length - DAY_MS / TIMEFRAME_MS[timeframe]];
  return first && last !== undefined ? ((Number(last) - first.open) / first.open) * 100 : null;
}

/** What the prices in view are: never let a replayed or made-up price read as a live one. */
function SourceBadge({ venue, exchange }: Readonly<{ venue: AccountVenue | undefined; exchange: string }>) {
  const source = useApp((s) => s.source);
  const recorded = useRecordedReplay();
  if (source === 'REPLAY') {
    return recorded
      ? <Badge tone="info" title={t('Recorded {name} one-minute bars, played back. These prices are past, not live.', { name: exchangeName(exchange) })}>{t('Past prices')}</Badge>
      : <Badge tone="info" title={t('Synthetic replay tape. These prices are not real.')}>{t('Synthetic')}</Badge>;
  }
  if (venue && venue !== 'PAPER') return <VenueBadge venue={venue} />;
  return <Badge tone="accent" title={t('USDT perpetuals from the {name} public feed. No API key needed.', { name: exchangeName(exchange) })}>{venue ? t('Live prices, paper fills') : t('Live prices')}</Badge>;
}

/** What stands under the chart down to the end of the first position: the tabs, the heading, the row and the gaps. */
const BELOW = 160;

/**
 * A chart height that leaves the first position in view. It is measured, since what stands above
 * the chart grows with a banner, with waiting suggestions and with a longer language.
 */
function useRoomAboveTable(): [RefObject<HTMLDivElement | null>, number] {
  const box = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(260);
  useLayoutEffect(() => {
    const main = box.current?.closest('main');
    if (!main) return;
    const measure = () => {
      if (!box.current) return;
      const top = box.current.getBoundingClientRect().top - main.getBoundingClientRect().top + main.scrollTop;
      setHeight(Math.round(Math.min(720, Math.max(260, main.clientHeight - top - BELOW))));
    };
    measure();
    // The chart's own height is below its top edge, so setting it never moves what is measured.
    const observer = new ResizeObserver(measure);
    observer.observe(main);
    for (const child of main.children) observer.observe(child);
    return () => observer.disconnect();
  }, []);
  return [box, height];
}

const Fact = ({ label, title, children }: { label: string; title?: string; children: React.ReactNode }) => (
  <span className="whitespace-nowrap" title={title}>{label} <span className="num text-ink-2">{children}</span></span>
);

export interface TradingChartProps {
  symbol: SymbolId;
  symbols: string[];
  onSymbol(symbol: SymbolId): void;
  quote: Quote | undefined;
  tick: string | undefined;
  accountId: string | undefined;
  venue: AccountVenue | undefined;
  /** The exchange whose own candles are read, when that is not OKX. */
  marketExchange: string | undefined;
}

export function TradingChart({ symbol, symbols, onSymbol, quote, tick, accountId, venue, marketExchange }: Readonly<TradingChartProps>) {
  const dateTime = useDateTime();
  const [box, height] = useRoomAboveTable();
  const [timeframe, setTimeframe] = useRemembered<Timeframe>('trading.timeframe', '5m', oneOf(TIMEFRAMES));
  const [indicators, setIndicators] = useRemembered('trading.indicators', false, isBoolean);
  const [showTrades, setShowTrades] = useRemembered('trading.showTrades', true, isBoolean);
  const { data: candles, error } = useCandles(symbol, timeframe, 400, marketExchange);
  const groups = groupByKind(symbols, useAssetKinds(marketExchange));
  const overlay = useTradeOverlay(showTrades ? accountId : undefined, symbol, timeframe, quote);
  const change = dayChangePct(candles ?? [], quote?.last, timeframe);
  const check = (label: string, checked: boolean, set: (value: boolean) => void) => (
    <label className="flex items-center gap-1.5 whitespace-nowrap text-ink-2">
      <input type="checkbox" checked={checked} onChange={(e) => set(e.target.checked)} className="accent-[var(--accent)]" /> {label}
    </label>
  );
  return (
    <Card className="p-3">
      <div className="mb-1.5 flex flex-wrap items-center gap-x-3 gap-y-2 px-2">
        <Select aria-label={t('Trading symbol')} className="w-36" value={symbol} onChange={(e) => onSymbol(e.target.value)}>
          {groups.length > 1
            ? groups.map((g) => <optgroup key={g.kind} label={assetKindLabel(g.kind)}>{g.symbols.map((s) => <option key={s} value={s}>{s}</option>)}</optgroup>)
            : symbols.map((s) => <option key={s} value={s}>{s}</option>)}
        </Select>
        <span className="num text-lg font-semibold" data-testid="ticker-last">{price(quote?.last, symbol, tick)}</span>
        {change !== null && <span className={`num text-xs ${pnlClass(change)}`}>{pct(change)} 24h</span>}
        <SourceBadge venue={venue} exchange={marketExchange ?? 'okx'} />
        <span className="ml-auto"><Segmented label={t('Timeframe')} value={timeframe} onChange={setTimeframe} options={TIMEFRAMES.map((value) => ({ value, label: value }))} /></span>
      </div>
      <div className="mb-1 flex flex-wrap items-center gap-x-4 gap-y-1 px-2 text-xs text-ink-3">
        <Fact label={t('Bid / Ask')} title={quote ? t('Quote {time}', { time: dateTime(quote.ts) }) : t('Waiting for a quote')}>{price(quote?.bid, symbol, tick)} / {price(quote?.ask, symbol, tick)}</Fact>
        <Fact label={t('Mark price')} title={quote?.markEstimated ? t('Estimated from mid') : undefined}>{quote?.markEstimated ? '≈ ' : ''}{price(quote?.mark, symbol, tick)}</Fact>
        <Fact label={t('Funding rate')} title={quote?.nextFundingTime ? t('Next {time}', { time: dateTime(quote.nextFundingTime) }) : undefined}>{quote?.fundingRate ? pct(Number(quote.fundingRate) * 100, 4) : '–'}</Fact>
        {check(t('Indicators'), indicators, setIndicators)}
        {accountId && check(t('Show trades'), showTrades, setShowTrades)}
        {accountId && showTrades && <ChartTradeSummary summary={overlay.summary} />}
      </div>
      {indicators && (
        <div className="mb-1 flex flex-wrap gap-x-3 px-2 text-xs text-ink-2">
          <span className="inline-flex items-center gap-1.5"><span className="h-0.5 w-3.5 rounded-full" style={{ background: 'var(--series-2)' }} />EMA 20</span>
          <span className="inline-flex items-center gap-1.5"><span className="h-0.5 w-3.5 rounded-full" style={{ background: 'var(--series-3)' }} />EMA 50</span>
          <span className="text-ink-3">{t('Volume in the main pane, then RSI 14, then MACD 12/26/9 with signal.')}</span>
        </div>
      )}
      {/* Three panes need a height of their own; the price alone leaves room for the positions below. */}
      <div ref={box} style={{ height: indicators ? 560 : height }} data-testid="trading-chart">
        {error
          ? <p className="px-5 py-20 text-center text-[13px] text-ink-3">{t('Could not load candles: {error}', { error })}</p>
          : <MarketChart candles={candles ?? []} symbol={symbol} tick={tick} timeframe={timeframe} quote={quote} showIndicators={indicators} priceLines={overlay.lines} markers={overlay.markers} notes={overlay.notes} />}
      </div>
    </Card>
  );
}
