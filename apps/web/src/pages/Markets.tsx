import { useState } from 'react';
import { TIMEFRAMES, type Candle, type DataSource, type SymbolId, type Timeframe } from '@mochiprep/shared';
import { ChartTradeSummary, MarketChart } from '@/components/charts';
import { NewsPanel } from '@/components/NewsPanel';
import { AccountPicker, useCurrentAccount } from '@/components/trading';
import { useTradeOverlay } from '@/components/useTradeOverlay';
import { FeedBadge, PageTitle } from '@/components/Shell';
import { Badge, Card, Segmented, Select, Stat, StatStrip } from '@/components/ui';
import { api } from '@/lib/api';
import { isBoolean, isString, oneOf, useRemembered } from '@/lib/remembered';
import { pct, pnlClass, price } from '@/lib/format';
import { useApp, useDateTime, useQuery, useRecordedReplay, useSymbols } from '@/store';
import { useEffect } from 'react';
import { t } from '@/lib/i18n';

/** `exchange` is another exchange than OKX, whose own candles are read. */
export function useCandles(symbol: SymbolId, timeframe: Timeframe, limit = 400, exchange?: string) {
  const source = useApp((s) => s.source);
  const [tick, setTick] = useState(0);
  // Periodic reload brings in closed-bar volume and indicator values the quote stream lacks.
  useEffect(() => {
    const timer = setInterval(() => setTick((t) => t + 1), source === 'LIVE' ? 30_000 : 5_000);
    return () => clearInterval(timer);
  }, [source]);
  return useQuery(
    () => api.get<Candle[]>(`/market/candles?source=${source}&symbol=${symbol}&timeframe=${timeframe}&limit=${limit}${exchange ? `&exchange=${exchange}` : ''}`),
    [source, symbol, timeframe, tick, exchange],
  );
}

/** What the prices on this page are. */
function marketsNote(source: DataSource, recorded: boolean): string {
  if (source === 'LIVE') return t('USDT perpetuals from the OKX public feed. No API key needed.');
  if (recorded) return t('Recorded OKX one-minute bars, played back. These prices are past, not live.');
  return t('Synthetic replay tape. These prices are not real.');
}

export function MarketsPage() {
  const dateTime = useDateTime();
  const source = useApp((s) => s.source);
  const symbols = useSymbols();
  // A remembered pair that was removed since falls back to BTC.
  const [picked, setSymbol] = useRemembered<SymbolId>('markets.symbol', 'BTCUSDT', isString);
  const symbol = symbols.includes(picked) ? picked : 'BTCUSDT';
  const [timeframe, setTimeframe] = useRemembered<Timeframe>('markets.timeframe', '15m', oneOf(TIMEFRAMES));
  const quote = useApp((s) => s.quotes[source][symbol]);
  const { data: candles, error } = useCandles(symbol, timeframe);
  const account = useCurrentAccount();
  const [showTrades, setShowTrades] = useRemembered('markets.showTrades', true, isBoolean);
  const overlay = useTradeOverlay(showTrades ? account?.id : undefined, symbol, timeframe, quote);

  const first = candles?.[Math.max(0, candles.length - Math.round(86_400_000 / { '1m': 60_000, '5m': 300_000, '15m': 900_000, '1h': 3_600_000, '4h': 14_400_000 }[timeframe]))];
  const change = quote && first ? ((Number(quote.last) - first.open) / first.open) * 100 : null;

  const recorded = useRecordedReplay();
  return (
    <>
      <PageTitle
        title={t('Markets')}
        description={marketsNote(source, recorded)}
        action={
          <div className="flex flex-wrap items-center gap-2">
            <Select aria-label={t('Symbol')} className="h-8 w-36 text-xs" value={symbol} onChange={(e) => setSymbol(e.target.value)}>
              {symbols.map((s) => <option key={s} value={s}>{s}</option>)}
            </Select>
            <Segmented label={t('Timeframe')} value={timeframe} onChange={setTimeframe} options={TIMEFRAMES.map((value) => ({ value, label: value }))} />
          </div>
        }
      />
      <StatStrip className="mb-3">
        <Stat label={t('{symbol} last', { symbol })} value={<span data-testid="ticker-last">{price(quote?.last, symbol)}</span>} sub={change === null ? undefined : <span className={pnlClass(change)}>{pct(change)} 24h</span>} />
        <Stat label={t('Bid / Ask')} value={<span className="text-sm whitespace-normal">{price(quote?.bid, symbol)} / {price(quote?.ask, symbol)}</span>} />
        <Stat label={t('Mark price')} value={price(quote?.mark, symbol)} sub={quote?.markEstimated ? t('Estimated from mid') : undefined} />
        <Stat label={t('Funding rate')} value={quote?.fundingRate ? pct(Number(quote.fundingRate) * 100, 4) : '–'} sub={quote?.nextFundingTime ? t('Next {time}', { time: dateTime(quote.nextFundingTime) }) : undefined} />
        <Stat label={t('Connection')} value={<FeedBadge />} sub={quote ? t('Quote {time}', { time: dateTime(quote.ts) }) : t('Waiting for a quote')} />
      </StatStrip>
      <Card className="p-3">
        <div className="mb-2 flex flex-wrap gap-2 px-2 text-xs text-ink-2">
          <span className="inline-flex items-center gap-1.5"><span className="h-0.5 w-3.5 rounded-full" style={{ background: 'var(--series-2)' }} />EMA 20</span>
          <span className="inline-flex items-center gap-1.5"><span className="h-0.5 w-3.5 rounded-full" style={{ background: 'var(--series-3)' }} />EMA 50</span>
          <span className="text-ink-3">{t('Volume in the main pane, then RSI 14, then MACD 12/26/9 with signal.')}</span>
          {source === 'REPLAY' && <Badge tone="info">{t('Synthetic')}</Badge>}
        </div>
        {account && (
          <div className="mb-2 flex flex-wrap items-center gap-3 px-2">
            <label className="flex items-center gap-2 text-xs text-ink-2">
              <input type="checkbox" checked={showTrades} onChange={(e) => setShowTrades(e.target.checked)} className="accent-[var(--accent)]" /> {t('Show trades')}
            </label>
            {showTrades && <AccountPicker className="h-8 w-52 text-xs" />}
            {showTrades && <ChartTradeSummary summary={overlay.summary} />}
          </div>
        )}
        <div className="h-[640px]">
          {error ? (
            <p className="px-5 py-20 text-center text-[13px] text-ink-3">{t('Could not load candles: {error}', { error })}</p>
          ) : (
            <MarketChart candles={candles ?? []} symbol={symbol} timeframe={timeframe} quote={quote} priceLines={overlay.lines} markers={overlay.markers} notes={overlay.notes} />
          )}
        </div>
      </Card>
      {source === 'LIVE' && <NewsPanel symbol={symbol} />}
    </>
  );
}
