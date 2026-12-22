//! The built-in pairs the owner removed from OKX's list. Other exchanges' lists are in
//! `exchange_pairs`. Their contract specs stay registered, so a position on
//! one can always be shown, sized and closed; only what offers, opens or follows a pair leaves
//! them out.

use std::collections::{HashMap, HashSet};

use mochi_core::paper::{PaperStore, StoreFailure};
use mochi_domain::{ExchangeId, InstrumentSpecification, ServerEvent, ToastLevel, Topic};
use mochi_store::{get_setting, set_setting, StoreError};

use super::Runtime;
use crate::error::ApiError;

const REMOVED_KEY: &str = "instruments.removedBuiltin";

impl Runtime {
    /// Reads the saved list at startup. One that cannot be read stops the start: taken as empty,
    /// removed pairs could be traded again, and the next removal would overwrite the list.
    pub(super) fn load_removed_pairs(&mut self) -> Result<(), StoreError> {
        let saved = get_setting::<Vec<String>>(self.connection(), REMOVED_KEY)?.unwrap_or_default();
        let removed: Vec<&'static str> = self
            .builtin
            .iter()
            .copied()
            .filter(|symbol| saved.iter().any(|s| s == symbol))
            .collect();
        // At least one pair always stays listed, so a list that leaves none is not one we wrote.
        if removed.len() < self.instruments.len() {
            self.removed_pairs = removed;
        }
        for symbol in &self.removed_pairs {
            self.feeds.okx.untrack(symbol);
        }
        Ok(())
    }

    pub(super) fn is_removed(&self, symbol: &str) -> bool {
        self.removed_pairs.contains(&symbol)
    }

    /// Whether the owner can pick `symbol`: registered, and not removed.
    pub fn offers(&self, symbol: &str) -> bool {
        self.has_instrument(symbol) && !self.is_removed(symbol)
    }

    /// `specs` without the removed pairs: what the web app lists.
    pub fn offered(&self, mut specs: Vec<InstrumentSpecification>) -> Vec<InstrumentSpecification> {
        specs.retain(|spec| !self.is_removed(&spec.symbol));
        specs
    }

    /// Why an order that opens or adds, or an agent, is refused on a removed pair.
    pub(super) fn assert_not_removed(&self, symbol: &str) -> Result<(), ApiError> {
        if self.is_removed(symbol) {
            return Err(ApiError::bad_request(format!(
                "{symbol} was removed. Add it in Settings first."
            )));
        }
        Ok(())
    }

    /// The caller has checked that nothing uses the pair.
    pub(super) fn remove_builtin(&mut self, symbol: &str) -> Result<(), ApiError> {
        let mut removed = self.removed_pairs.clone();
        removed.extend(self.builtin.iter().copied().filter(|s| *s == symbol));
        self.save_removed(removed)?;
        self.feeds.okx.untrack(symbol);
        self.invalidate(&[Topic::Instruments]);
        Ok(())
    }

    /// Puts a removed pair back, with the spec it kept. `None` when it was not removed.
    pub fn restore_builtin(
        &mut self,
        symbol: &str,
    ) -> Result<Option<InstrumentSpecification>, ApiError> {
        if !self.is_removed(symbol) {
            return Ok(None);
        }
        let mut removed = self.removed_pairs.clone();
        removed.retain(|s| *s != symbol);
        self.save_removed(removed)?;
        self.feeds.okx.track(symbol);
        self.invalidate(&[Topic::Instruments]);
        Ok(self
            .instruments
            .iter()
            .find(|spec| spec.symbol == symbol)
            .cloned())
    }

    fn save_removed(&mut self, removed: Vec<&'static str>) -> Result<(), ApiError> {
        set_setting(self.connection(), REMOVED_KEY, &removed).map_err(|e| self.api_error(e))?;
        self.removed_pairs = removed;
        Ok(())
    }

    /// Puts back every removed pair an account holds a position on, or an open order MochiPrep
    /// knows: one from an account that was disconnected during the removal, or a position opened in
    /// the exchange's own app. An unfilled order placed in that app is not seen here until it
    /// fills, since the venue adapters list positions and not plain orders. Without quotes its exits and protection could not work. Runs every live tick, so a
    /// failed read is tried again a second later.
    pub(super) fn restore_held_pairs(&mut self) {
        if self.removed_pairs.is_empty() && self.exchange_listings.is_empty() {
            return;
        }
        let mut held = match self.held_symbols() {
            Ok(held) => held,
            Err(error) => {
                tracing::warn!("could not read what the accounts hold: {error}");
                return;
            }
        };
        let okx = held.remove(&ExchangeId::okx()).unwrap_or_default();
        self.restore_held_exchange_pairs(&held);
        for symbol in self.removed_pairs.clone() {
            if !okx.contains(symbol) {
                continue;
            }
            match self.restore_builtin(symbol) {
                Ok(_) => self.emit(ServerEvent::Toast {
                    level: ToastLevel::Warn,
                    message: format!(
                        "{symbol} is back in the pair list: an account has a position or an open order on it"
                    ),
                }),
                Err(error) => {
                    tracing::warn!("could not restore {symbol}: {}", error.message());
                }
            }
        }
    }

    /// By exchange: the same symbol on two exchanges is two pairs.
    fn held_symbols(&self) -> Result<HashMap<ExchangeId, HashSet<String>>, StoreFailure> {
        let store = self.engine.store();
        let mut by_exchange: HashMap<ExchangeId, HashSet<String>> = HashMap::new();
        for account in store.list_accounts()? {
            let held = by_exchange.entry(account.market()).or_default();
            if let Some(session) = self.exchange_session(&account.id) {
                let positions = session.engine.positions();
                held.extend(positions.into_iter().map(|p| p.position.symbol));
            }
            let positions = store.list_open_positions(&account.id)?;
            held.extend(positions.into_iter().map(|p| p.symbol));
            let orders = store.list_open_orders(&account.id)?;
            held.extend(orders.into_iter().map(|o| o.symbol));
        }
        Ok(by_exchange)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use mochi_domain::{ExchangeId, FeedStatus, Quote};

    use crate::runtime::live_feed::{ExchangeFeed, LiveFeed, OfflineFeed};
    use crate::{RuntimeHandle, RuntimeOptions};

    #[derive(Default)]
    struct Recording(Mutex<Vec<String>>);

    impl LiveFeed for Recording {
        fn track(&self, symbol: &str) {
            self.0.lock().unwrap().push(format!("track {symbol}"));
        }
        fn untrack(&self, symbol: &str) {
            self.0.lock().unwrap().push(format!("untrack {symbol}"));
        }
        fn get_quote(&self, _: &str) -> Option<Quote> {
            None
        }
        fn status(&self) -> FeedStatus {
            OfflineFeed.status()
        }
    }

    /// Taken as empty, an unreadable list would let removed pairs trade again.
    #[tokio::test]
    async fn an_unreadable_list_stops_the_start() {
        let db = mochi_store::open_in_memory().unwrap();
        mochi_store::set_setting(&db, super::REMOVED_KEY, &"BTCUSDT").unwrap();
        let mut options = RuntimeOptions::new(db);
        options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
        assert!(RuntimeHandle::start(options).is_err());
    }

    /// During an exchange's first connect its feed already runs while its pairs are still being
    /// listed. A pair restored then must be followed there too, or it would never get quotes.
    #[tokio::test]
    async fn a_feed_whose_exchange_has_not_listed_yet_follows_too() {
        let mut options = RuntimeOptions::new(mochi_store::open_in_memory().unwrap());
        options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
        let runtime = RuntimeHandle::start(options).unwrap();
        let feed = Arc::new(Recording::default());
        let inserted = feed.clone();
        runtime
            .call(move |r| {
                let source =
                    mochi_plugin_host::PluginSource::InProcess(Arc::new(|_, _| Box::pin(async {})));
                let serving = Arc::new(mochi_plugin_host::Supervisor::new(
                    source,
                    Arc::new(|text: &str| text.to_string()),
                    mochi_plugin_host::RestartPolicy::default(),
                ));
                let exchange = ExchangeId::new("bybit").unwrap();
                assert!(!r.exchange_listings.contains_key(&exchange));
                r.feeds.insert(
                    exchange.clone(),
                    ExchangeFeed {
                        feed: inserted,
                        serving,
                    },
                );
                // OKX's list is its own.
                r.remove_instrument("ETHUSDT").unwrap();
                r.remove_exchange_pair(&exchange, "BTCUSDT").unwrap();
                r.add_exchange_pair(&exchange, "BTCUSDT").unwrap();
            })
            .await
            .unwrap();
        assert_eq!(
            *feed.0.lock().unwrap(),
            ["untrack BTCUSDT", "track BTCUSDT"]
        );
        runtime.shutdown().await;
    }
}
