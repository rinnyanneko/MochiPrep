//! Each exchange's own pair list, and the market data of exchanges that only paper accounts use.
//!
//! OKX's list is its registry without the removed pairs (see [`super::removed_pairs`]). Every other
//! exchange's is a list of symbols: the specs always come from that exchange's own plugin. Nothing
//! matches pairs across exchanges, since one symbol can name different assets.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use mochi_core::paper::{PaperStore, StoreFailure};
use mochi_domain::registry::Instruments;
use mochi_domain::{
    AccountVenue, DataSource, ExchangeId, InstrumentSpecification, PaperAccount, Quote,
    ServerEvent, ToastLevel, Topic, DEFAULT_SYMBOLS,
};
use mochi_store::{get_setting, set_setting, StoreError};
use serde::Serialize;
use tokio::time::Instant;

use super::ai_api::NoAutoPairs;
use super::exchange::Bracket;
use super::plugins::{display_name, needs_plugin};
use super::{execution, Runtime, RuntimeHandle};
use crate::error::ApiError;

const PAIRS_KEY: &str = "instruments.exchangePairs";
const SPECS_KEY: &str = "instruments.exchangeSpecs";
const BRACKETS_KEY: &str = "instruments.exchangeBrackets";

/// How long a failed start of a paper account's market data waits before the next try.
const PAPER_FEED_RETRY: Duration = Duration::from_secs(30);

type Lists = BTreeMap<String, Vec<String>>;
type SavedBrackets = BTreeMap<String, BTreeMap<String, Bracket>>;
type SavedSpecs = BTreeMap<String, Vec<InstrumentSpecification>>;

/// What the runtime knows of other exchanges' pairs beyond one connect, by exchange id.
#[derive(Default)]
pub(super) struct ExchangePairs {
    /// The pairs the owner keeps on each other exchange. One without an entry has the built-in
    /// list.
    lists: Lists,
    /// The last brackets read for each exchange's pairs, the stricter of every account's in that
    /// session. Only for paper accounts and the pair list: a real or Demo account trades on
    /// brackets read in its own environment since the start.
    brackets: SavedBrackets,
    /// When each exchange's market data was last started for a paper account.
    tried: HashMap<ExchangeId, Instant>,
    /// Exchanges whose paper specs changed but could not be saved, tried again on the next refresh.
    unsaved: HashSet<ExchangeId>,
}

/// One exchange's pair list, for Settings and the forms that choose an exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairList {
    pub exchange: ExchangeId,
    pub name: String,
    pub symbols: Vec<String>,
    /// Those of them an agent added, which leave once nothing uses them.
    #[serde(rename = "agentAdded", skip_serializing_if = "Vec::is_empty")]
    pub agent_added: Vec<String>,
    /// Why no agent on it can choose its own pairs now, as a code the web app has a text for.
    #[serde(rename = "noAutoPairs", skip_serializing_if = "Option::is_none")]
    pub no_auto_pairs: Option<&'static str>,
}

fn default_list() -> Vec<String> {
    DEFAULT_SYMBOLS.iter().map(|s| s.to_string()).collect()
}

impl Runtime {
    /// Reads the saved lists, brackets and paper specs at startup. A list that cannot be read stops
    /// the start, as for the removed pairs.
    ///
    /// Before this version every exchange offered OKX's list, so the first start gives each
    /// exchange in use that list as its own, with the pairs its accounts and agents use.
    pub(super) fn load_exchange_pairs(&mut self) -> Result<(), StoreError> {
        let saved = get_setting::<Lists>(self.connection(), PAIRS_KEY)?;
        let first = saved.is_none();
        self.exchange_pairs.lists = saved.unwrap_or_default();
        self.exchange_pairs.brackets =
            get_setting(self.connection(), BRACKETS_KEY)?.unwrap_or_default();
        let specs: SavedSpecs = get_setting(self.connection(), SPECS_KEY)?.unwrap_or_default();
        for (id, specs) in specs {
            let Some(exchange) = ExchangeId::new(&id) else {
                continue;
            };
            let mut registry = Instruments::empty();
            for spec in specs {
                registry.register(spec);
            }
            self.engine.set_market_instruments(&exchange, registry);
        }
        if !first {
            return Ok(());
        }
        let accounts = match self.engine.store().list_accounts() {
            Ok(accounts) => accounts,
            Err(error) => {
                tracing::warn!("could not read the accounts for the pair lists: {error}");
                return Ok(());
            }
        };
        let shared = self.pair_list(&ExchangeId::okx());
        let mut complete = true;
        for account in accounts {
            let exchange = account.market();
            if exchange == ExchangeId::okx()
                || self.exchange_pairs.lists.contains_key(exchange.as_str())
            {
                continue;
            }
            let (in_use, read) = self.symbols_in_use(&exchange);
            complete &= read;
            let mut list = shared.clone();
            let mut in_use: Vec<String> = in_use.into_iter().collect();
            in_use.sort();
            in_use.retain(|symbol| !list.contains(symbol));
            list.extend(in_use);
            self.exchange_pairs
                .lists
                .insert(exchange.as_str().to_string(), list);
        }
        // A list that may lack a pair in use is not saved, so the next start makes it again.
        if complete {
            set_setting(self.connection(), PAIRS_KEY, &self.exchange_pairs.lists)?;
        }
        Ok(())
    }

    /// The pairs the owner keeps on `exchange`, in the order added. Once it has listed its
    /// contracts, only those it has.
    pub fn pair_list(&self, exchange: &ExchangeId) -> Vec<String> {
        if *exchange == ExchangeId::okx() {
            let offered = self.offered(self.instruments.clone());
            return offered.into_iter().map(|spec| spec.symbol).collect();
        }
        let mut list = match self.exchange_pairs.lists.get(exchange.as_str()) {
            Some(list) => list.clone(),
            None => default_list(),
        };
        if let Some(listed) = self.exchange_listings.get(exchange) {
            let listed: HashSet<&str> = listed.iter().map(|spec| spec.symbol.as_str()).collect();
            list.retain(|symbol| listed.contains(symbol.as_str()));
        }
        list
    }

    /// Whether the owner can pick `symbol` on `exchange`.
    pub fn offers_on(&self, exchange: &ExchangeId, symbol: &str) -> bool {
        if *exchange == ExchangeId::okx() {
            return self.offers(symbol);
        }
        match self.exchange_pairs.lists.get(exchange.as_str()) {
            Some(list) => list.iter().any(|s| s == symbol),
            None => DEFAULT_SYMBOLS.contains(&symbol),
        }
    }

    /// `specs` of `exchange` without the pairs its list leaves out: what the web app shows.
    pub fn offered_on(
        &self,
        exchange: &ExchangeId,
        mut specs: Vec<InstrumentSpecification>,
    ) -> Vec<InstrumentSpecification> {
        specs.retain(|spec| self.offers_on(exchange, &spec.symbol));
        specs
    }

    /// OKX's list, and that of every other exchange whose plugin is installed.
    pub fn pair_lists(&self) -> Vec<PairList> {
        std::iter::once(ExchangeId::okx())
            .chain(self.plugins.installed_others())
            .map(|exchange| PairList {
                name: display_name(&exchange),
                symbols: self.pair_list(&exchange),
                agent_added: self.agent_added(&exchange).to_vec(),
                no_auto_pairs: self.no_auto_pairs(&exchange).map(|why| match why {
                    NoAutoPairs::Offline => "OFFLINE",
                    NoAutoPairs::Plugin(_) => "PLUGIN",
                    NoAutoPairs::OldPlugin => "OLD_PLUGIN",
                }),
                exchange,
            })
            .collect()
    }

    /// The known pairs of `exchange` nothing new may open on, for its engines.
    pub(super) fn closed_pairs(&self, exchange: &ExchangeId) -> Vec<String> {
        if *exchange == ExchangeId::okx() {
            return self.removed_pairs.iter().map(|s| s.to_string()).collect();
        }
        // From everything it lists, not only the registry: a pair just removed has left the
        // registry, and an order checked before the removal must still be stopped.
        let listed = self.exchange_listings.get(exchange).into_iter().flatten();
        let mut closed: Vec<String> = listed
            .map(|spec| spec.symbol.clone())
            .chain(
                self.known_specs(exchange)
                    .into_iter()
                    .map(|spec| spec.symbol),
            )
            .filter(|symbol| !self.offers_on(exchange, symbol))
            .collect();
        closed.sort();
        closed.dedup();
        closed
    }

    /// Why an order that opens or adds, or an agent, is refused on a pair the owner does not keep
    /// on `exchange`.
    pub(super) fn assert_offered_on(
        &self,
        exchange: &ExchangeId,
        symbol: &str,
    ) -> Result<(), ApiError> {
        if *exchange == ExchangeId::okx() {
            return self.assert_not_removed(symbol);
        }
        if self.offers_on(exchange, symbol) {
            return Ok(());
        }
        Err(ApiError::bad_request(not_in_list(exchange, symbol)))
    }

    /// Puts a contract `exchange` lists in its pair list. The caller has just read it from the
    /// exchange.
    pub fn add_exchange_pair(
        &mut self,
        exchange: &ExchangeId,
        symbol: &str,
    ) -> Result<(), ApiError> {
        if self.offers_on(exchange, symbol) {
            return Err(ApiError::bad_request(format!("{symbol} is already added")));
        }
        self.change_list(exchange, symbol, true)
    }

    /// Takes a pair nothing on `exchange` uses out of its list.
    pub fn remove_exchange_pair(
        &mut self,
        exchange: &ExchangeId,
        symbol: &str,
    ) -> Result<(), ApiError> {
        if *exchange == ExchangeId::okx() {
            self.remove_instrument(symbol)?;
            self.forget_mark(exchange, symbol);
            return Ok(());
        }
        // Not the list as shown: a pair the exchange delisted has to be able to leave too.
        if !self.offers_on(exchange, symbol) {
            return Err(ApiError::bad_request(format!(
                "{symbol} is not an added pair"
            )));
        }
        if self.pair_list(exchange).iter().all(|s| s == symbol) {
            return Err(ApiError::bad_request("Keep at least one pair"));
        }
        self.assert_unused_on(exchange, symbol)?;
        self.change_list(exchange, symbol, false)?;
        self.forget_mark(exchange, symbol);
        Ok(())
    }

    fn change_list(
        &mut self,
        exchange: &ExchangeId,
        symbol: &str,
        keep: bool,
    ) -> Result<(), ApiError> {
        let mut lists = self.exchange_pairs.lists.clone();
        let list = lists
            .entry(exchange.as_str().to_string())
            .or_insert_with(default_list);
        list.retain(|s| s != symbol);
        if keep {
            list.push(symbol.to_string());
        }
        set_setting(self.connection(), PAIRS_KEY, &lists).map_err(|e| self.api_error(e))?;
        self.exchange_pairs.lists = lists;
        // Here too, since the registry refresh does nothing until the exchange has listed, while
        // its feed may already run.
        if let Some(feed) = self.feeds.get(exchange) {
            if keep {
                feed.track(symbol);
            } else {
                feed.untrack(symbol);
            }
        }
        self.refresh_exchange_registry(exchange);
        self.invalidate(&[Topic::Instruments]);
        Ok(())
    }

    /// Adds every pair an account on another exchange holds but its list leaves out: a position
    /// opened in the exchange's own app, say. Without quotes its exits and protection could not
    /// work. The pair must be one the exchange lists. Runs with `restore_held_pairs`.
    pub(super) fn restore_held_exchange_pairs(
        &mut self,
        held: &HashMap<ExchangeId, HashSet<String>>,
    ) {
        for (exchange, symbols) in held {
            let Some(listed) = self.exchange_listings.get(exchange) else {
                continue;
            };
            let missing: Vec<String> = listed
                .iter()
                .map(|spec| &spec.symbol)
                .filter(|symbol| symbols.contains(*symbol) && !self.offers_on(exchange, symbol))
                .cloned()
                .collect();
            for symbol in missing {
                match self.change_list(exchange, &symbol, true) {
                    Ok(()) => self.emit(ServerEvent::Toast {
                        level: ToastLevel::Warn,
                        message: format!(
                            "{symbol} is back in the {} pair list: an account has a position or an open order on it",
                            display_name(exchange)
                        ),
                    }),
                    Err(error) => {
                        tracing::warn!("could not restore {symbol}: {}", error.message());
                    }
                }
            }
        }
    }

    // ---- paper accounts on another exchange -------------------------------------------------

    /// Brackets kept from earlier sessions, to lie under the ones read in this one.
    pub(super) fn saved_brackets(&self, exchange: &ExchangeId) -> HashMap<String, Bracket> {
        let saved = self.exchange_pairs.brackets.get(exchange.as_str());
        saved
            .into_iter()
            .flatten()
            .map(|(symbol, bracket)| (symbol.clone(), bracket.clone()))
            .collect()
    }

    /// Keeps what this session read for the next start. A failed write only means reading again.
    pub(super) fn save_brackets(&mut self, exchange: &ExchangeId) {
        let merged = self.merged_brackets(exchange).into_iter().collect();
        self.exchange_pairs
            .brackets
            .insert(exchange.as_str().to_string(), merged);
        if let Err(error) = set_setting(
            self.connection(),
            BRACKETS_KEY,
            &self.exchange_pairs.brackets,
        ) {
            tracing::warn!("could not save the leverage brackets: {error}");
        }
    }

    /// Gives the paper engine `exchange`'s contracts, and keeps them for the next start: a paper
    /// position must be shown and valued before its exchange has answered, and after its plugin is
    /// gone. A pair in use that the exchange no longer lists keeps its last spec, for its exit.
    pub(super) fn refresh_paper_market(
        &mut self,
        exchange: &ExchangeId,
        in_use: &HashSet<String>,
        complete: bool,
    ) {
        let by_symbol = |registry: &Instruments| -> BTreeMap<String, InstrumentSpecification> {
            let specs = registry.specs().cloned();
            specs.map(|spec| (spec.symbol.clone(), spec)).collect()
        };
        let old = self
            .engine
            .market_instruments(exchange)
            .map(by_symbol)
            .unwrap_or_default();
        let mut next = old.clone();
        next.retain(|symbol, _| !complete || in_use.contains(symbol));
        next.extend(
            self.contract_registry(exchange)
                .map(by_symbol)
                .unwrap_or_default(),
        );
        if next == old && !self.exchange_pairs.unsaved.contains(exchange) {
            return;
        }
        let mut registry = Instruments::empty();
        for spec in next.values() {
            registry.register(spec.clone());
        }
        self.engine.set_market_instruments(exchange, registry);
        let saved = get_setting::<SavedSpecs>(self.connection(), SPECS_KEY).and_then(|saved| {
            let mut saved = saved.unwrap_or_default();
            saved.insert(exchange.as_str().to_string(), next.into_values().collect());
            set_setting(self.connection(), SPECS_KEY, &saved)
        });
        match saved {
            Ok(()) => {
                self.exchange_pairs.unsaved.remove(exchange);
            }
            Err(error) => {
                self.exchange_pairs.unsaved.insert(exchange.clone());
                tracing::warn!("could not save {}'s contracts: {error}", exchange.as_str());
            }
        }
    }

    /// Adds the replay's pairs of other exchanges to the paper engine's registries, and keeps them
    /// for the next start, as [`Self::refresh_paper_market`] does with a listing. A spec the
    /// registry already holds stays as it is.
    pub(super) fn keep_paper_specs(&mut self, specs: Vec<(ExchangeId, InstrumentSpecification)>) {
        let mut by_exchange: BTreeMap<String, Vec<InstrumentSpecification>> = BTreeMap::new();
        for (exchange, spec) in specs {
            let known = self.engine.market_instruments(&exchange);
            if known.is_some_and(|registry| registry.get(&spec.symbol).is_some()) {
                continue;
            }
            by_exchange
                .entry(exchange.as_str().to_string())
                .or_default()
                .push(spec);
        }
        for (id, added) in by_exchange {
            let Some(exchange) = ExchangeId::new(&id) else {
                continue;
            };
            let mut registry = Instruments::empty();
            let known = self.engine.market_instruments(&exchange);
            for spec in known.into_iter().flat_map(Instruments::specs) {
                registry.register(spec.clone());
            }
            for spec in added {
                registry.register(spec);
            }
            let next: Vec<InstrumentSpecification> = registry.specs().cloned().collect();
            self.engine.set_market_instruments(&exchange, registry);
            let saved = get_setting::<SavedSpecs>(self.connection(), SPECS_KEY).and_then(|saved| {
                let mut saved = saved.unwrap_or_default();
                saved.insert(id.clone(), next);
                set_setting(self.connection(), SPECS_KEY, &saved)
            });
            if let Err(error) = saved {
                self.exchange_pairs.unsaved.insert(exchange);
                tracing::warn!("could not save {id}'s contracts: {error}");
            }
        }
    }

    /// A live quote of another exchange: to the paper accounts on it, then to the web app.
    pub(super) fn on_exchange_quote(&mut self, exchange: ExchangeId, quote: Quote) {
        let known = self
            .engine
            .market_instruments(&exchange)
            .is_some_and(|registry| registry.get(&quote.symbol).is_some());
        if known {
            let result = self.engine.on_market_quote(&exchange, &quote);
            self.handle_engine_events();
            if let Err(error) = result {
                tracing::warn!(error = %self.redact(&error.to_string()), "live quote failed in the paper engine");
            }
        }
        self.events.emit_exchange_quote(exchange, quote);
    }

    /// The other exchanges live paper accounts trade.
    pub(super) fn paper_markets(&self) -> Result<HashSet<ExchangeId>, StoreFailure> {
        Ok(self
            .engine
            .store()
            .list_accounts()?
            .iter()
            .filter(|account| on_paper_elsewhere(account))
            .map(PaperAccount::market)
            .collect())
    }

    /// Why a paper account cannot be made on `exchange`: without its plugin it would have no
    /// prices and no contracts.
    pub fn assert_paper_market(
        &self,
        exchange: &ExchangeId,
        source: DataSource,
    ) -> Result<(), ApiError> {
        if *exchange == ExchangeId::okx() {
            return Ok(());
        }
        let Some(manifest) = self.plugins.manifest(exchange) else {
            return Err(ApiError::bad_request(needs_plugin(exchange)));
        };
        let history = manifest
            .feed
            .as_ref()
            .is_some_and(|feed| feed.history_page > 0);
        if source == DataSource::Replay && !history {
            return Err(ApiError::bad_request(format!(
                "{} has no replay data. Update its plugin.",
                display_name(exchange)
            )));
        }
        Ok(())
    }

    /// On every live tick: starts the market data of exchanges only paper accounts use. A connect
    /// starts its own; a plugin that was installed again, or failed, is tried here.
    pub(super) fn start_paper_feeds(&mut self) {
        if !self.exchange_feeds_online {
            return;
        }
        let markets = match self.paper_markets() {
            Ok(markets) => markets,
            Err(error) => {
                tracing::warn!("could not read the paper accounts: {error}");
                return;
            }
        };
        for exchange in markets {
            let running = self.feeds.other(&exchange).is_some()
                && self.exchange_listings.contains_key(&exchange);
            let tried = self.exchange_pairs.tried.get(&exchange);
            if running
                || self.plugins.manifest(&exchange).is_none()
                || self.plugins_changing.contains(&exchange)
                || tried.is_some_and(|at| at.elapsed() < PAPER_FEED_RETRY)
            {
                continue;
            }
            let Some(runtime) = self.handle.clone() else {
                return;
            };
            self.exchange_pairs
                .tried
                .insert(exchange.clone(), Instant::now());
            tokio::spawn(async move {
                let Some(runtime) = runtime.upgrade() else {
                    return;
                };
                if let Err(error) = runtime.list_exchange(&exchange, true).await {
                    tracing::warn!(
                        exchange = exchange.as_str(),
                        "could not start market data for a paper account: {}",
                        error.message()
                    );
                }
            });
        }
    }

    /// The paper engine's specs of `exchange` that it no longer lists (or has not listed yet): kept
    /// for the exits of the positions and orders on them, never for an entry.
    pub(super) fn retained_paper(&self, exchange: &ExchangeId) -> Vec<InstrumentSpecification> {
        let Some(registry) = self.engine.market_instruments(exchange) else {
            return Vec::new();
        };
        let known: HashSet<String> = self
            .known_specs(exchange)
            .into_iter()
            .map(|spec| spec.symbol)
            .collect();
        let retained = registry
            .specs()
            .filter(|spec| !known.contains(&spec.symbol));
        retained.cloned().collect()
    }

    /// Whether `account` is a paper account on another exchange that no longer lists `symbol`:
    /// its position there may only be closed.
    pub(super) fn delisted_paper(&self, account: &PaperAccount, symbol: &str) -> bool {
        let exchange = account.market();
        // A replay trades the bars of when its exchange listed the pair.
        account.source == DataSource::Live
            && account.venue == AccountVenue::Paper
            && exchange != ExchangeId::okx()
            && !self.awaits_brackets(&exchange, symbol)
            && self
                .contract_registry(&exchange)
                .is_some_and(|registry| registry.get(symbol).is_none())
    }

    /// Whether `symbol` waits for a bracket read before `account` may open on it: one in its own
    /// environment for an exchange account, any for a paper one.
    pub(super) fn awaits_brackets_for(&self, account: &PaperAccount, symbol: &str) -> bool {
        match execution::exchange_of(&account.venue) {
            Some((exchange, environment)) => {
                self.awaits_brackets_in(&exchange, environment, symbol)
            }
            None => self.awaits_brackets(&account.market(), symbol),
        }
    }
}

pub(super) fn not_in_list(exchange: &ExchangeId, symbol: &str) -> String {
    format!(
        "{symbol} is not in the {} pair list. Add it in Settings first.",
        display_name(exchange)
    )
}

/// A live paper account on an exchange other than OKX, whose feed always runs.
fn on_paper_elsewhere(account: &PaperAccount) -> bool {
    account.venue == AccountVenue::Paper
        && account.source == DataSource::Live
        && account.market() != ExchangeId::okx()
}

impl RuntimeHandle {
    /// Every contract `exchange`'s plugin lists, read without any key, and its registry filled from
    /// them. Starts the plugin and its feed when they do not run; with no account using them they
    /// stop again as idle.
    pub async fn list_exchange(
        &self,
        exchange: &ExchangeId,
        fresh: bool,
    ) -> Result<Vec<InstrumentSpecification>, ApiError> {
        let _using = self.use_plugin(exchange).await?;
        let id = exchange.clone();
        let (feed, serving) = self
            .call(move |r| {
                let (serving, _) = r.plugins.venue(&id)?;
                Ok::<_, ApiError>((r.exchange_feed(&id), serving))
            })
            .await??;
        let listed = match feed.list_instruments(fresh).await {
            Ok(listed) => listed,
            Err(text) => return Err(self.call(move |r| r.api_error(text)).await?),
        };
        let id = exchange.clone();
        self.call(move |r| {
            if !r.plugins.is_current(&id, &serving) {
                return Err(ApiError::conflict(format!(
                    "The {} plugin changed. Try again.",
                    display_name(&id)
                )));
            }
            let first = !r.exchange_listings.contains_key(&id);
            r.fill_exchange_registry(&id, listed.clone());
            if first {
                r.invalidate(&[Topic::Instruments]);
            }
            Ok(listed)
        })
        .await?
    }
}
