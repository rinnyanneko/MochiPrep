//! The pairs agents added to the exchanges' lists.
//!
//! Quotes, contract rules and entries work only for a pair on its exchange's list, so an agent
//! that chooses its own pairs adds the ones it picks. Those are marked, and leave the list once no
//! agent, position or order uses them. One the owner adds too loses its mark and stays.

use std::collections::BTreeMap;
use std::time::Duration;

use mochi_core::paper::PaperStore;
use mochi_domain::{AccountVenue, ExchangeId, InstrumentSpecification, PaperAccount, Topic};
use mochi_store::{get_setting, set_setting};
use tokio::time::Instant;

use super::Runtime;
use crate::error::ApiError;

const MARKS_KEY: &str = "instruments.agentPairs";
/// Each look reads every agent, position and open order.
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// By exchange id. The same symbol on two exchanges is two pairs.
type Marks = BTreeMap<String, Vec<String>>;

#[derive(Default)]
pub(super) struct AgentPairs {
    marks: Marks,
    looked: Option<Instant>,
}

impl Runtime {
    /// Reads the marks at startup. Marks that cannot be read do not stop the start, as the pair
    /// lists do: without them a pair only stays that could have left.
    pub(super) fn load_agent_pairs(&mut self) {
        match get_setting::<Marks>(self.connection(), MARKS_KEY) {
            Ok(marks) => self.agent_pairs.marks = marks.unwrap_or_default(),
            Err(error) => tracing::warn!("could not read which pairs agents added: {error}"),
        }
    }

    /// The pairs of `exchange`'s list an agent added and the owner did not.
    pub fn agent_added(&self, exchange: &ExchangeId) -> &[String] {
        let marked = self.agent_pairs.marks.get(exchange.as_str());
        marked.map_or(&[], Vec::as_slice)
    }

    /// Puts a pair an agent picked on `exchange`'s list, marked as the agent's, unless it is there
    /// already. `spec` is from the exchange's own contract list.
    pub fn take_pair(
        &mut self,
        exchange: &ExchangeId,
        spec: &InstrumentSpecification,
    ) -> Result<(), ApiError> {
        if self.offers_on(exchange, &spec.symbol) {
            return Ok(());
        }
        if *exchange == ExchangeId::okx() {
            self.assert_not_removed(&spec.symbol)?;
        }
        // Marked first: a pair listed without its mark would never leave again.
        self.set_mark(exchange, &spec.symbol, true)?;
        let added = if *exchange == ExchangeId::okx() {
            self.add_instrument(spec.clone())
        } else {
            self.add_exchange_pair(exchange, &spec.symbol)
        };
        if added.is_err() {
            self.forget_mark(exchange, &spec.symbol);
        }
        added
    }

    /// The owner wants `symbol` too, so it stays whatever agents do. `true` when it is on the list
    /// because an agent had added it.
    pub fn keep_pair(&mut self, exchange: &ExchangeId, symbol: &str) -> Result<bool, ApiError> {
        if !self.agent_added(exchange).iter().any(|s| s == symbol) {
            return Ok(false);
        }
        self.set_mark(exchange, symbol, false)?;
        self.invalidate(&[Topic::Instruments]);
        Ok(self.offers_on(exchange, symbol))
    }

    /// The pair left the list, so its mark goes. One that cannot be saved goes at the next look.
    pub(super) fn forget_mark(&mut self, exchange: &ExchangeId, symbol: &str) {
        if let Err(error) = self.keep_pair(exchange, symbol) {
            tracing::warn!("could not forget who added {symbol}: {}", error.message());
        }
    }

    /// Takes out every pair an agent added that no agent, position or order uses any more. The
    /// owner's own button does it, whose refusal says that something still does.
    pub(super) fn drop_unused_agent_pairs(&mut self) {
        self.agent_pairs.looked = Some(Instant::now());
        for (id, symbols) in self.agent_pairs.marks.clone() {
            let Some(exchange) = ExchangeId::new(&id) else {
                continue;
            };
            if self.may_hold_unseen(&exchange) {
                continue;
            }
            for symbol in symbols {
                if !self.offers_on(&exchange, &symbol) {
                    self.forget_mark(&exchange, &symbol);
                } else {
                    let _ = self.remove_exchange_pair(&exchange, &symbol);
                }
            }
        }
    }

    /// Whether an account on `exchange` may hold something only its session could tell. A position
    /// on a pair that left the list would not be shown when the account connects again.
    fn may_hold_unseen(&self, exchange: &ExchangeId) -> bool {
        let unseen = |account: &PaperAccount| {
            account.venue != AccountVenue::Paper
                && account.market() == *exchange
                && self.exchange_session(&account.id).is_none()
        };
        match self.engine.store().list_accounts() {
            Ok(accounts) => accounts.iter().any(unseen),
            Err(error) => {
                tracing::warn!("could not read the accounts: {error}");
                true
            }
        }
    }

    /// [`Self::drop_unused_agent_pairs`] on the live tick: a position on a pair no agent has any
    /// more can close at any time.
    pub(super) fn look_for_unused_agent_pairs(&mut self) {
        let looked = self.agent_pairs.looked;
        if !looked.is_some_and(|at| at.elapsed() < LOOK_EVERY) {
            self.drop_unused_agent_pairs();
        }
    }

    fn set_mark(&mut self, exchange: &ExchangeId, symbol: &str, on: bool) -> Result<(), ApiError> {
        let mut marks = self.agent_pairs.marks.clone();
        let marked = marks.entry(exchange.as_str().to_string()).or_default();
        marked.retain(|s| s != symbol);
        if on {
            marked.push(symbol.to_string());
        }
        marks.retain(|_, symbols| !symbols.is_empty());
        set_setting(self.connection(), MARKS_KEY, &marks).map_err(|e| self.api_error(e))?;
        self.agent_pairs.marks = marks;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use mochi_core::paper::CreateAccountArgs;
    use mochi_domain::{default_instrument, DataSource, ExchangeId, InstrumentSpecification};
    use mochi_store::set_setting;
    use serde_json::json;

    use super::*;
    use crate::{RuntimeHandle, RuntimeOptions};

    fn sui() -> InstrumentSpecification {
        let mut spec = default_instrument("SOLUSDT").unwrap();
        spec.symbol = "SUIUSDT".into();
        spec
    }

    fn started(db: rusqlite::Connection) -> RuntimeHandle {
        let mut options = RuntimeOptions::new(db);
        options.replay_minutes = Some(mochi_market::tape::WARMUP_MINUTES + 10);
        RuntimeHandle::start(options).unwrap()
    }

    fn runtime() -> RuntimeHandle {
        started(mochi_store::open_in_memory().unwrap())
    }

    const ORDER: &str = "INSERT INTO orders (id,account_id,client_order_id,symbol,side,type,
        quantity,price,leverage,reduce_only,close_position,status,filled_quantity,reserved_margin,
        created_at,updated_at) VALUES ('use','acct','c','SUIUSDT','BUY','LIMIT','1','1',1,0,0,
        'OPEN','0','1',1,1)";
    const POSITION: &str = "INSERT INTO positions (id,account_id,symbol,side,quantity,entry_price,
        leverage,margin,liquidation_price,status,realized_pnl,fees_paid,funding_paid,max_quantity,
        last_funding_time,opened_at) VALUES ('use','acct','SUIUSDT','LONG','1','1',1,'1','0',
        'OPEN','0','0','0','1',1,1)";
    const AGENT: &str = "INSERT INTO agents (id,name,provider_id,model,symbol,symbols,timeframe,
        strategy,account_id,risk,interval_sec,status,running,created_at) VALUES ('use','A','p','m',
        'BTCUSDT','[\"BTCUSDT\",\"SUIUSDT\"]','15m','','acct','{}',900,'IDLE',0,1)";

    #[tokio::test]
    async fn a_pair_an_agent_added_leaves_when_nothing_uses_it() {
        for id in ["okx", "bybit"] {
            let rt = runtime();
            rt.call(move |r| {
                let exchange = ExchangeId::new(id).unwrap();
                let account = CreateAccountArgs {
                    name: "A".into(),
                    source: DataSource::Live,
                    market_exchange: Some(exchange.clone()),
                    initial_balance: None,
                    is_demo: None,
                    config: None,
                };
                let account = r.engine_mut().create_account(account).unwrap().id;
                let provider = "INSERT INTO providers (id,name,kind,default_model,extra_headers,
                    created_at) VALUES ('p','P','OPENAI','m','{}',1)";
                r.connection().execute(provider, []).unwrap();

                r.take_pair(&exchange, &sui()).unwrap();
                assert!(r.offers_on(&exchange, "SUIUSDT"));
                assert_eq!(r.agent_added(&exchange), ["SUIUSDT"]);
                for (table, used) in [
                    ("agents", AGENT),
                    ("positions", POSITION),
                    ("orders", ORDER),
                ] {
                    r.connection()
                        .execute(&used.replace("acct", &account), [])
                        .unwrap();
                    r.drop_unused_agent_pairs();
                    assert!(r.offers_on(&exchange, "SUIUSDT"), "{id}: {table}");
                    assert_eq!(r.agent_added(&exchange), ["SUIUSDT"], "{id}: {table}");
                    let gone = format!("DELETE FROM {table} WHERE id='use'");
                    r.connection().execute(&gone, []).unwrap();
                }
                r.drop_unused_agent_pairs();
                assert!(!r.offers_on(&exchange, "SUIUSDT"), "{id}");
                assert!(r.agent_added(&exchange).is_empty(), "{id}");
                let saved = get_setting::<Marks>(r.connection(), MARKS_KEY).unwrap();
                assert!(saved.unwrap().is_empty(), "{id}");
            })
            .await
            .unwrap();
            rt.shutdown().await;
        }
    }

    /// Without its session nothing tells what an exchange account holds.
    #[tokio::test]
    async fn a_pair_stays_while_an_exchange_account_is_disconnected() {
        for (id, venue) in [("okx", "OKX_LIVE"), ("bybit", "BYBIT_DEMO")] {
            let rt = runtime();
            rt.call(move |r| {
                let exchange = ExchangeId::new(id).unwrap();
                let other = ExchangeId::new(if id == "okx" { "bybit" } else { "okx" }).unwrap();
                let account = CreateAccountArgs {
                    name: "A".into(),
                    source: DataSource::Live,
                    market_exchange: Some(exchange.clone()),
                    initial_balance: None,
                    is_demo: None,
                    config: None,
                };
                let account = r.engine_mut().create_account(account).unwrap().id;
                let sql = "UPDATE accounts SET venue=? WHERE id=?";
                r.connection().execute(sql, [venue, &account]).unwrap();
                r.take_pair(&exchange, &sui()).unwrap();
                r.take_pair(&other, &sui()).unwrap();
                r.drop_unused_agent_pairs();
                assert!(r.offers_on(&exchange, "SUIUSDT"), "{id}");
                assert_eq!(r.agent_added(&exchange), ["SUIUSDT"], "{id}");
                // It says nothing of another exchange's pairs.
                assert!(!r.offers_on(&other, "SUIUSDT"), "{id}");

                let sql = "UPDATE accounts SET venue='PAPER' WHERE id=?";
                r.connection().execute(sql, [&account]).unwrap();
                r.drop_unused_agent_pairs();
                assert!(!r.offers_on(&exchange, "SUIUSDT"), "{id}");
            })
            .await
            .unwrap();
            rt.shutdown().await;
        }
    }

    /// The exchange does not list it any more, so the shown list leaves it out already.
    #[tokio::test]
    async fn a_delisted_pair_leaves_too() {
        let rt = runtime();
        rt.call(|r| {
            let bybit = ExchangeId::new("bybit").unwrap();
            r.take_pair(&bybit, &sui()).unwrap();
            let listed = vec![default_instrument("BTCUSDT").unwrap()];
            r.exchange_listings.insert(bybit.clone(), listed);
            r.drop_unused_agent_pairs();
            assert!(!r.offers_on(&bybit, "SUIUSDT"));
            assert!(r.agent_added(&bybit).is_empty());
            // The last pair that can be traded stays.
            assert!(r.remove_exchange_pair(&bybit, "BTCUSDT").is_err());
        })
        .await
        .unwrap();
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn only_a_pair_an_agent_added_is_marked() {
        let rt = runtime();
        rt.call(|r| {
            let okx = ExchangeId::okx();
            r.add_instrument(sui()).unwrap();
            r.take_pair(&okx, &sui()).unwrap();
            assert!(r.agent_added(&okx).is_empty());
            assert!(!r.keep_pair(&okx, "SUIUSDT").unwrap());
            r.drop_unused_agent_pairs();
            assert!(r.offers_on(&okx, "SUIUSDT"));

            // One the owner wants too stays, whatever agents do.
            let mut ton = sui();
            ton.symbol = "TONUSDT".into();
            r.take_pair(&okx, &ton).unwrap();
            assert!(r.keep_pair(&okx, "TONUSDT").unwrap());
            r.drop_unused_agent_pairs();
            assert!(r.offers_on(&okx, "TONUSDT"));

            // The owner said no to a built-in pair: an agent cannot bring it back.
            r.remove_exchange_pair(&okx, "BTCUSDT").unwrap();
            let btc = default_instrument("BTCUSDT").unwrap();
            assert!(r.take_pair(&okx, &btc).is_err());
            assert!(!r.offers_on(&okx, "BTCUSDT"));
        })
        .await
        .unwrap();
        rt.shutdown().await;
    }

    /// The owner's own button takes the mark along: added again by the owner, the pair is theirs.
    #[tokio::test]
    async fn a_pair_the_owner_removes_loses_its_mark() {
        let rt = runtime();
        rt.call(|r| {
            for id in ["okx", "bybit"] {
                let exchange = ExchangeId::new(id).unwrap();
                r.take_pair(&exchange, &sui()).unwrap();
                r.remove_exchange_pair(&exchange, "SUIUSDT").unwrap();
                assert!(r.agent_added(&exchange).is_empty(), "{id}");
            }
        })
        .await
        .unwrap();
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn an_unreadable_mark_list_removes_nothing() {
        let db = mochi_store::open_in_memory().unwrap();
        mochi_store::save_instrument(&db, &sui()).unwrap();
        set_setting(&db, MARKS_KEY, &json!("SUIUSDT")).unwrap();
        let rt = started(db);
        rt.call(|r| {
            r.drop_unused_agent_pairs();
            assert!(r.offers_on(&ExchangeId::okx(), "SUIUSDT"));
        })
        .await
        .unwrap();
        rt.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_live_tick_looks_once_a_minute() {
        let rt = runtime();
        let offered = async || {
            let offered = rt.call(|r| r.offers("SUIUSDT"));
            offered.await.unwrap()
        };
        rt.call(|r| {
            r.live_tick();
            r.take_pair(&ExchangeId::okx(), &sui()).unwrap();
            r.live_tick();
        })
        .await
        .unwrap();
        assert!(offered().await);
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        rt.call(|r| r.live_tick()).await.unwrap();
        assert!(!offered().await);
        rt.shutdown().await;
    }
}
