import { useEffect, useState } from 'react';
import type { Candle, SymbolId, Timeframe } from '@mochiprep/shared';
import { api } from '@/lib/api';
import { useApp, useQuery } from '@/store';

/** `exchange` is another exchange than OKX, whose own candles are read. */
export function useCandles(symbol: SymbolId, timeframe: Timeframe, limit = 400, exchange?: string) {
  const source = useApp((s) => s.source);
  const [tick, setTick] = useState(0);
  // Periodic reload brings in closed-bar volume and indicator values the quote stream lacks.
  useEffect(() => {
    const timer = setInterval(() => setTick((n) => n + 1), source === 'LIVE' ? 30_000 : 5_000);
    return () => clearInterval(timer);
  }, [source]);
  const on = exchange ? '&exchange=' + exchange : '';
  const key = `${source}/${exchange ?? 'okx'}/${symbol}/${timeframe}`;
  const { data, error, reload } = useQuery(
    () => api.get<Candle[]>(`/market/candles?source=${source}&symbol=${symbol}&timeframe=${timeframe}&limit=${limit}${on}`).then((candles) => ({ key, candles })),
    [source, symbol, timeframe, tick, exchange],
  );
  // `useQuery` keeps the last answer while the next loads and after it fails: another pair's or
  // exchange's bars must never stand in for these.
  return { data: data?.key === key ? data.candles : null, error, reload };
}
