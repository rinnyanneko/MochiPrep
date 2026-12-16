//! The built-in pairs the owner removed. Their contract specs stay registered, so a position on
//! one can always be shown, sized and closed; only what offers, opens or follows a pair leaves
//! them out.

use std::collections::HashSet;

use mochi_core::paper::{PaperStore, StoreFailure};
use mochi_domain::{ExchangeId, InstrumentSpecification, ServerEvent, ToastLevel, Topic};
use mochi_store::{get_setting, set_setting};

use super::Runtime;
use crate::error::ApiError;

const REMOVED_KEY: &str = "instruments.removedBuiltin";

impl Runtime {
    /// Reads the saved list at startup. One that cannot be read counts as empty: every pair is
    /// then offered, as before there was a list.
    pub(super) fn load_removed_pairs(&mut self) {
        let saved =
            get_setting::<Vec<String>>(self.connection(), REMOVED_KEY).unwrap_or_else(|error| {
                tracing::warn!("could not read the removed pairs: {error}");
                None
            });
        let saved = saved.unwrap_or_default();
        let removed: Vec<&'static str> = self
            .builtin
            .iter()
            .copied()
            .filter(|symbol| saved.iter().any(|s| s == symbol))
            .collect();
        // The replay has only the built-in pairs, so a list of all of them is not one we wrote.
        if removed.len() < self.builtin.len() {
            self.removed_pairs = removed;
        }
        for symbol in &self.removed_pairs {
            self.feeds.okx.untrack(symbol);
        }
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
        if self.removed_pairs.len() + 1 >= self.builtin.len() {
            return Err(ApiError::bad_request(
                "Keep at least one built-in pair: the replay has no others",
            ));
        }
        let mut removed = self.removed_pairs.clone();
        removed.extend(self.builtin.iter().copied().filter(|s| *s == symbol));
        self.save_removed(removed)?;
        self.feeds.okx.untrack(symbol);
        for exchange in self.other_listed_exchanges() {
            if let Some(feed) = self.feeds.get(&exchange) {
                feed.untrack(symbol);
            }
        }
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
        for exchange in self.other_listed_exchanges() {
            let listed = self
                .known_specs(&exchange)
                .iter()
                .any(|spec| spec.symbol == symbol);
            if let Some(feed) = self.feeds.get(&exchange).filter(|_| listed) {
                feed.track(symbol);
            }
        }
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

    fn other_listed_exchanges(&self) -> Vec<ExchangeId> {
        self.exchange_listings.keys().cloned().collect()
    }

    /// Puts back every removed pair an account holds a position or an open order on: one from an
    /// account that was disconnected during the removal, or from a trade in the exchange's own
    /// app. Without quotes its exits and protection could not work. Runs every live tick, so a
    /// failed read is tried again a second later.
    pub(super) fn restore_held_pairs(&mut self) {
        if self.removed_pairs.is_empty() {
            return;
        }
        let held = match self.held_symbols() {
            Ok(held) => held,
            Err(error) => {
                tracing::warn!("could not read what the accounts hold: {error}");
                return;
            }
        };
        for symbol in self.removed_pairs.clone() {
            if !held.contains(symbol) {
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

    fn held_symbols(&self) -> Result<HashSet<String>, StoreFailure> {
        let store = self.engine.store();
        let mut held = HashSet::new();
        for account in store.list_accounts()? {
            if let Some(session) = self.exchange_session(&account.id) {
                let positions = session.engine.positions();
                held.extend(positions.into_iter().map(|p| p.position.symbol));
            }
            let positions = store.list_open_positions(&account.id)?;
            held.extend(positions.into_iter().map(|p| p.symbol));
            let orders = store.list_open_orders(&account.id)?;
            held.extend(orders.into_iter().map(|o| o.symbol));
        }
        Ok(held)
    }
}
