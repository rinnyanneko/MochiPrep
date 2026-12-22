//! What the trading engine asks of an exchange. The neutral rows, requests and errors live in
//! `mochi-plugin-protocol` (they are also the plugin wire format) and are re-exported here, so
//! `mochi_exchange::venue::*` is unchanged. This file keeps the adapter trait.

use std::future::Future;
use std::pin::Pin;

pub use mochi_plugin_protocol::manifest::{Capabilities, NativeProtection};
pub use mochi_plugin_protocol::venue::*;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One exchange account, as the trading engine uses it. Every call is one request (or one
/// lookup) on the exchange; the adapter never retries a write.
pub trait VenueAdapter: Send + Sync {
    /// Shown in texts the engine writes, e.g. "OKX".
    fn name(&self) -> &str;
    fn account_config(&self) -> BoxFuture<'_, Result<VenueAccountConfig, VenueError>>;
    fn contract(&self, symbol: &str) -> BoxFuture<'_, Result<VenueContract, VenueError>>;
    fn balance(&self) -> BoxFuture<'_, Result<Option<VenueBalance>, VenueError>>;
    fn positions(&self) -> BoxFuture<'_, Result<Vec<VenuePosition>, VenueError>>;
    /// Newest update first. `after` asks for those last updated before it (ms).
    fn positions_history(
        &self,
        after: Option<i64>,
    ) -> BoxFuture<'_, Result<Vec<VenueClosedPosition>, VenueError>>;
    /// Paged by bill id: `after` asks for bills older than it.
    fn execution_history(
        &self,
        after: Option<u64>,
    ) -> BoxFuture<'_, Result<Vec<VenueBill>, VenueError>>;
    fn recent_fills(&self, symbol: &str) -> BoxFuture<'_, Result<Vec<VenueFill>, VenueError>>;
    fn set_leverage(&self, symbol: &str, leverage: u32) -> BoxFuture<'_, Result<(), VenueError>>;
    /// The exchange's order id. A lost answer is `Unknown`: look the order up, never resend.
    fn place_order(&self, order: VenuePlaceOrder) -> BoxFuture<'_, Result<String, VenueError>>;
    /// `None` only when the exchange positively says the order does not exist.
    fn get_order(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> BoxFuture<'_, Result<Option<VenueOrder>, VenueError>>;
    fn cancel_order(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> BoxFuture<'_, Result<(), VenueError>>;
    /// The exchange's algo id. A lost answer is `Unknown`: look the algo up, never resend.
    fn place_algo(&self, algo: VenuePlaceAlgo) -> BoxFuture<'_, Result<String, VenueError>>;
    fn pending_algos(&self, kind: AlgoKind) -> BoxFuture<'_, Result<Vec<VenueAlgo>, VenueError>>;
    /// `None` only on an empty answer. A not-found answer is a `Rejection` whose kind is
    /// `Some(RejectKind::NotFound)`, which the engine reads as "no such algo"; every other
    /// refusal is an error too.
    fn get_algo(
        &self,
        client_algo_id: &str,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>>;
    /// Looks up an attached stop-loss or take-profit leg on an exchange that names such legs
    /// itself ([`Capabilities::attached_algo_ids`] false): `attached` says which entry it hangs
    /// from. The engine calls it only for such an exchange, so the default is the plain lookup.
    fn get_attached_algo(
        &self,
        client_algo_id: &str,
        _attached: AttachedRef,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>> {
        self.get_algo(client_algo_id)
    }
    fn cancel_algos(&self, items: Vec<VenueCancelAlgo>) -> BoxFuture<'_, Result<(), VenueError>>;
    /// What the exchange holds itself. The default is OKX's: every protection kind, and attached
    /// legs that keep the client ids the engine gives them. An exchange that takes no legs on its
    /// entries (`attached_protection` false) gets each leg placed by the engine after the fill,
    /// the stop loss first.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            native_protection: NativeProtection {
                stop_loss: true,
                take_profit: true,
                trailing: true,
                trailing_spread: true,
                trailing_stages: true,
            },
            key_permissions: true,
            demo: true,
            client_order_lookup_window_secs: None,
            attached_algo_ids: true,
            attached_protection: true,
            replaces_lost_stops: false,
            account_stream: false,
        }
    }
    /// The exchange's client-id form of our order id (OKX: `to_cl_ord_id`).
    fn client_order_id(&self, order_id: &str) -> String;
    fn client_algo_id(&self, order_id: &str) -> String;
    /// The exchange's own instrument id, which the engine keys venue rows by.
    fn instrument_id(&self, symbol: &str) -> String;
    /// The most fills [`VenueAdapter::recent_fills`] returns; a shorter list is complete.
    fn recent_fills_page(&self) -> usize;
    /// The page size of [`VenueAdapter::execution_history`]; a shorter page is the last.
    fn execution_history_page(&self) -> usize;
    /// The page size of [`VenueAdapter::positions_history`]; a shorter page is the last.
    fn positions_history_page(&self) -> usize;
}
