//! What the engine tests share: a store run like the server's actor, an OKX adapter wrapper's
//! pass-through methods, the engine's clock, arming and id hooks, and the standard market buy.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use mochi_domain::{
    default_account_config, AccountVenue, DataSource, EntryOrderType, InstrumentSpecification,
    OrderRequest, OrderSide, PaperAccount, RiskSettings,
};
use mochi_exchange::engine::{ArmedFlag, NewId, Now, Rows, StoreAccess, StoreWork};
use mochi_okx::BoxFuture;
use mochi_store::SqlitePaperStore;

/// The store and its instruments, every piece of work run alone, to completion.
pub struct Local(pub Mutex<(SqlitePaperStore, Vec<InstrumentSpecification>)>);

impl StoreAccess for Local {
    fn run(&self, work: StoreWork) -> BoxFuture<'static, ()> {
        {
            let inner = self.0.lock().unwrap();
            work(&Rows {
                store: &inner.0,
                instruments: &inner.1,
                removed: &[],
            });
        }
        Box::pin(async {})
    }
}

/// A live OKX account named TESTX, uid 42, that holds no funds yet.
pub fn testx_account(id: &str, live_limits: RiskSettings, created_at: i64) -> PaperAccount {
    PaperAccount {
        id: id.into(),
        name: "TESTX".into(),
        source: DataSource::Live,
        venue: AccountVenue::okx_live(),
        market_exchange: None,
        exchange_uid: Some("42".into()),
        master_uid: None,
        group_label: None,
        live_limits: Some(live_limits),
        is_demo: false,
        initial_balance: "1000".into(),
        wallet_balance: "0".into(),
        used_margin: "0".into(),
        realized_pnl: "0".into(),
        fees_paid: "0".into(),
        funding_paid: "0".into(),
        config: default_account_config(),
        created_at,
    }
}

/// The engine's clock: whatever `clock` holds.
pub fn now_of(clock: &Arc<AtomicI64>) -> Now {
    let clock = clock.clone();
    Arc::new(move || clock.load(Ordering::SeqCst))
}

/// The engine's arming: whatever `armed` holds.
pub fn armed_of(armed: &Arc<AtomicBool>) -> ArmedFlag {
    let armed = armed.clone();
    Arc::new(move || armed.load(Ordering::SeqCst))
}

/// The engine's row ids, `<prefix>_<n>` counting up from `ids`.
pub fn ids_of(ids: Arc<AtomicU64>) -> NewId {
    Arc::new(move |prefix: &str| format!("{prefix}_{}", ids.fetch_add(1, Ordering::SeqCst) + 1))
}

/// The counter behind every fresh idempotency key in a test binary.
pub static NEXT_KEY: AtomicU64 = AtomicU64::new(0);

/// A market buy of `quantity` BTCUSDT at 3x on `account`, under a fresh key.
pub fn market_buy(account: &str, quantity: &str, stop_loss: Option<&str>) -> OrderRequest {
    OrderRequest {
        trailing_stages: Vec::new(),
        account_id: account.into(),
        client_order_id: format!("key-{}", NEXT_KEY.fetch_add(1, Ordering::SeqCst)),
        symbol: "BTCUSDT".into(),
        side: OrderSide::Buy,
        order_type: EntryOrderType::Market,
        quantity: quantity.into(),
        price: None,
        leverage: 3,
        reduce_only: None,
        stop_loss: stop_loss.map(Into::into),
        take_profit: None,
        trailing_stop: None,
        agent_id: None,
        decision_id: None,
    }
}

/// The `VenueAdapter` methods named, each passed to `self.inner` unchanged, for a wrapper that
/// changes only the rest. Reached through `#[macro_use] mod common;`.
// Only the binaries that wrap the adapter use it.
#[allow(unused_macros)]
macro_rules! pass_to_inner {
    ($($method:ident),* $(,)?) => { $( pass_to_inner!(@ $method); )* };
    (@ account_config) => {
        fn account_config(
            &self,
        ) -> ::mochi_okx::BoxFuture<
            '_,
            Result<::mochi_exchange::venue::VenueAccountConfig, ::mochi_exchange::venue::VenueError>,
        > {
            self.inner.account_config()
        }
    };
    (@ contract) => {
        fn contract(
            &self,
            symbol: &str,
        ) -> ::mochi_okx::BoxFuture<
            '_,
            Result<::mochi_exchange::venue::VenueContract, ::mochi_exchange::venue::VenueError>,
        > {
            self.inner.contract(symbol)
        }
    };
    (@ balance) => {
        fn balance(
            &self,
        ) -> ::mochi_okx::BoxFuture<
            '_,
            Result<Option<::mochi_exchange::venue::VenueBalance>, ::mochi_exchange::venue::VenueError>,
        > {
            self.inner.balance()
        }
    };
    (@ positions) => {
        fn positions(
            &self,
        ) -> ::mochi_okx::BoxFuture<
            '_,
            Result<Vec<::mochi_exchange::venue::VenuePosition>, ::mochi_exchange::venue::VenueError>,
        > {
            self.inner.positions()
        }
    };
    (@ positions_history) => {
        fn positions_history(
            &self,
            after: Option<i64>,
        ) -> ::mochi_okx::BoxFuture<
            '_,
            Result<
                Vec<::mochi_exchange::venue::VenueClosedPosition>,
                ::mochi_exchange::venue::VenueError,
            >,
        > {
            self.inner.positions_history(after)
        }
    };
    (@ execution_history) => {
        fn execution_history(
            &self,
            after: Option<u64>,
        ) -> ::mochi_okx::BoxFuture<
            '_,
            Result<Vec<::mochi_exchange::venue::VenueBill>, ::mochi_exchange::venue::VenueError>,
        > {
            self.inner.execution_history(after)
        }
    };
    (@ recent_fills) => {
        fn recent_fills(
            &self,
            symbol: &str,
        ) -> ::mochi_okx::BoxFuture<
            '_,
            Result<Vec<::mochi_exchange::venue::VenueFill>, ::mochi_exchange::venue::VenueError>,
        > {
            self.inner.recent_fills(symbol)
        }
    };
    (@ set_leverage) => {
        fn set_leverage(
            &self,
            symbol: &str,
            leverage: u32,
        ) -> ::mochi_okx::BoxFuture<'_, Result<(), ::mochi_exchange::venue::VenueError>> {
            self.inner.set_leverage(symbol, leverage)
        }
    };
    (@ place_order) => {
        fn place_order(
            &self,
            order: ::mochi_exchange::venue::VenuePlaceOrder,
        ) -> ::mochi_okx::BoxFuture<'_, Result<String, ::mochi_exchange::venue::VenueError>> {
            self.inner.place_order(order)
        }
    };
    (@ get_order) => {
        fn get_order(
            &self,
            symbol: &str,
            client_order_id: &str,
        ) -> ::mochi_okx::BoxFuture<
            '_,
            Result<Option<::mochi_exchange::venue::VenueOrder>, ::mochi_exchange::venue::VenueError>,
        > {
            self.inner.get_order(symbol, client_order_id)
        }
    };
    (@ cancel_order) => {
        fn cancel_order(
            &self,
            symbol: &str,
            client_order_id: &str,
        ) -> ::mochi_okx::BoxFuture<'_, Result<(), ::mochi_exchange::venue::VenueError>> {
            self.inner.cancel_order(symbol, client_order_id)
        }
    };
    (@ place_algo) => {
        fn place_algo(
            &self,
            algo: ::mochi_exchange::venue::VenuePlaceAlgo,
        ) -> ::mochi_okx::BoxFuture<'_, Result<String, ::mochi_exchange::venue::VenueError>> {
            self.inner.place_algo(algo)
        }
    };
    (@ cancel_algos) => {
        fn cancel_algos(
            &self,
            items: Vec<::mochi_exchange::venue::VenueCancelAlgo>,
        ) -> ::mochi_okx::BoxFuture<'_, Result<(), ::mochi_exchange::venue::VenueError>> {
            self.inner.cancel_algos(items)
        }
    };
    (@ client_order_id) => {
        fn client_order_id(&self, order_id: &str) -> String {
            self.inner.client_order_id(order_id)
        }
    };
    (@ client_algo_id) => {
        fn client_algo_id(&self, order_id: &str) -> String {
            self.inner.client_algo_id(order_id)
        }
    };
    (@ instrument_id) => {
        fn instrument_id(&self, symbol: &str) -> String {
            self.inner.instrument_id(symbol)
        }
    };
    (@ recent_fills_page) => {
        fn recent_fills_page(&self) -> usize {
            self.inner.recent_fills_page()
        }
    };
    (@ execution_history_page) => {
        fn execution_history_page(&self) -> usize {
            self.inner.execution_history_page()
        }
    };
    (@ positions_history_page) => {
        fn positions_history_page(&self) -> usize {
            self.inner.positions_history_page()
        }
    };
}
