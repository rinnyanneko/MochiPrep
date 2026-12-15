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
  return useQuery(
    () => api.get<Candle[]>(`/market/candles?source=${source}&symbol=${symbol}&timeframe=${timeframe}&limit=${limit}${exchange ? `&exchange=${exchange}` : ''}`),
    [source, symbol, timeframe, tick, exchange],
  );
}
