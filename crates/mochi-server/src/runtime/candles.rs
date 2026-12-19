//! Candles for a chart, from whichever market it shows: the app's own charts and a chat's.

use mochi_domain::{Candle, DataSource, ExchangeId, Timeframe};

use super::plugins::display_name;
use super::RuntimeHandle;
use crate::error::ApiError;

impl RuntimeHandle {
    /// Oldest first. The pair must be tradable on that source, as for an order. Live candles come
    /// from OKX REST (at most 300, cached 3 s), awaited outside the runtime task; another
    /// `exchange`'s from its own feed, for a pair in its registry: one a partial listing left
    /// waiting for its brackets is refused, as for an order. `None` is OKX.
    pub async fn market_candles(
        &self,
        exchange: Option<ExchangeId>,
        source: DataSource,
        symbol: &str,
        timeframe: Timeframe,
        limit: usize,
    ) -> Result<Vec<Candle>, ApiError> {
        let pair = symbol.to_string();
        let live = match exchange {
            // Another exchange's replay bars are the loaded replay's, whatever it lists today.
            Some(exchange) if source == DataSource::Replay => {
                return self
                    .call(move |r| r.replay_candles_on(&exchange, &pair, timeframe, limit))
                    .await?;
            }
            Some(exchange) => {
                let feed = self.call(move |r| {
                    let name = display_name(&exchange);
                    // A pair waiting for its brackets is not listed yet (ruling 2).
                    if let Some(text) = r.not_tradable_on(&exchange, &pair) {
                        return Err(ApiError::bad_request(text));
                    }
                    r.live_feed_of(&exchange).ok_or_else(|| {
                        ApiError::bad_request(format!(
                            "Live {name} market data runs only while a {name} account is connected or a paper account trades there"
                        ))
                    })
                });
                feed.await??
            }
            None => {
                let replay = self.call(move |r| {
                    r.assert_tradable(&pair, source)?;
                    Ok::<_, ApiError>(match source {
                        DataSource::Replay => Some(r.replay_candles(&pair, timeframe, limit)),
                        DataSource::Live => None,
                    })
                });
                if let Some(candles) = replay.await?? {
                    return Ok(candles);
                }
                self.call(|r| r.live()).await?
            }
        };
        match live.candles(symbol, timeframe, limit).await {
            Ok(candles) => Ok(candles),
            Err(message) => Err(self.call(move |r| r.api_error(message)).await?),
        }
    }
}
