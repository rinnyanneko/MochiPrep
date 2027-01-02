//! Node's `ExecutionEngine` seam: routes and agents trade through one trait, whichever engine is
//! behind the account. The paper engine runs synchronously on the runtime task, one `call` per
//! operation. An OKX engine runs its network work off the task, in its account's own queue, and
//! reaches the database only through short `call`s back to the task, so it never holds the
//! runtime while it waits on OKX.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use mochi_core::paper::{DailyRisk, PaperStore, ProtectionResult};
use mochi_decimal::Dec;
use mochi_domain::{
    AccountBalance, AccountVenue, DataSource, Environment, ExchangeId, Order, OrderRequest,
    OrderResult, PaperAccount, PositionView, Protection, StagePlan, Topic,
};
use mochi_exchange::engine::{
    EngineDeps, EngineError, ExchangeEngine, Now, Rows, StoreAccess, StoreWork, UnprotectedFill,
    UnsentOrder,
};
use mochi_exchange::venue::{BoxFuture as VenueFuture, VenueAdapter};
#[cfg(feature = "test-seams")]
use mochi_plugin_host::PluginVenue;
use tokio::sync::{broadcast, mpsc};
use zeroize::Zeroizing;

use super::plugins::{display_name, needs_plugin};
use super::{stopped, Command, LiveFeed, Runtime, RuntimeHandle};
use crate::error::ApiError;

/// Who asked for a protection change, as Node's `setProtection` meta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionMeta {
    pub client_order_id: String,
    pub agent_id: Option<String>,
    pub decision_id: Option<String>,
    /// Keep the trailing stop in force and ignore the one in the change. The engine reads it in
    /// the same serialized step as the change, so a concurrent trailing edit is never undone.
    pub keep_trailing: bool,
    /// Trailing stages to set, an empty list to remove them. None keeps those in force, unless
    /// the change sets a trailing stop, which replaces them.
    pub stages: Option<Vec<StagePlan>>,
    pub keep_take_profit: bool,
    pub checked: Option<mochi_exchange::engine::CheckedProtection>,
}

/// A refused protection change. `after` is Node's `ProtectionChangeError.after`: set when the
/// change was refused part-way, and then it is what is in force, including legs already placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionFailure {
    pub error: ApiError,
    pub after: Option<Protection>,
}

impl ProtectionFailure {
    fn refused(error: ApiError) -> Self {
        ProtectionFailure { error, after: None }
    }
}

/// The position a close is for.
#[derive(Clone, Debug)]
pub struct ClosePosition {
    pub id: String,
    /// The size the owner agreed to close: refused when the position has any other by then.
    pub agreed: Option<String>,
}

/// One account's trading, as routes and agents see it. Errors are already the HTTP answer: a
/// refusal is a 400 with its reason, secrets removed.
pub trait ExecutionEngine: Send + Sync {
    fn place_order(&self, request: OrderRequest) -> BoxFuture<'_, Result<OrderResult, ApiError>>;
    /// An agent's entry, whose quantity was worked out to lose at most `risk_pct` percent of the
    /// equity at its stop loss.
    fn place_sized_order(
        &self,
        request: OrderRequest,
        risk_pct: f64,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>>;
    fn reduce_position(
        &self,
        _request: OrderRequest,
        _position_id: String,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        Box::pin(async { Err(ApiError::bad_request("An OKX position is required")) })
    }
    fn close_agent_position(
        &self,
        _request: OrderRequest,
        _position_id: String,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        Box::pin(async { Err(ApiError::bad_request("An OKX position is required")) })
    }
    fn cancel_order(&self, order_id: String) -> BoxFuture<'_, Result<(), ApiError>>;
    /// Closes `fraction` (0 < fraction <= 1) of the position, reduce-only, even when disarmed.
    fn close_position(
        &self,
        account_id: String,
        symbol: String,
        fraction: f64,
        client_order_id: String,
        position: Option<ClosePosition>,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>>;
    fn positions(&self, account_id: String) -> BoxFuture<'_, Result<Vec<PositionView>, ApiError>>;
    fn open_orders(&self, account_id: String) -> BoxFuture<'_, Result<Vec<Order>, ApiError>>;
    fn balance(&self, account_id: String) -> BoxFuture<'_, Result<AccountBalance, ApiError>>;
    /// Realized and unrealized change since 00:00 UTC, for the daily-loss limit.
    fn daily_risk(&self, account_id: String) -> BoxFuture<'_, Result<DailyRisk, ApiError>>;
    /// Replaces the whole protection of an open position. A `None` leg removes that leg. While
    /// the result is `pending`, an exchange has not confirmed a placement and the old legs are
    /// still in force.
    fn set_protection(
        &self,
        account_id: String,
        symbol: String,
        protection: Protection,
        meta: ProtectionMeta,
    ) -> BoxFuture<'_, Result<ProtectionResult, ProtectionFailure>>;
    /// The protection in force for a position, as the runner and risk engine see it.
    fn protection_of(
        &self,
        account_id: String,
        symbol: String,
    ) -> BoxFuture<'_, Result<Protection, ApiError>>;
}

/// Which engine trades an account, resolved on the runtime task.
#[derive(Clone)]
pub enum ExecutionTarget {
    Paper,
    Exchange(Arc<ExchangeEngine>),
}

/// A run of failed syncs on one session.
#[derive(Clone, Debug)]
pub(super) struct SyncFailing {
    pub since: tokio::time::Instant,
    pub kind: &'static str,
    /// The exchange's refusal code, when the failure was a refusal that carried one.
    pub code: Option<String>,
    /// The last failure's text, for the toast when the run outlasts the grace period.
    pub text: String,
}

/// A connected exchange account. Sessions live in memory only, so a restart forgets them.
pub(super) struct ExchangeSession {
    pub engine: Arc<ExchangeEngine>,
    /// The exchange and environment, from the account's venue; fixed for the session's life.
    pub exchange: ExchangeId,
    pub environment: Environment,
    pub armed: Arc<AtomicBool>,
    /// Names the session and its ceilings to the web app, which sends it back to arm: a new
    /// session has a new one, and so has a session whose ceilings changed, so the same id always
    /// means the ceilings shown with it. Random rather than counted: a count starts from zero
    /// again after a restart, when a page left open could name a session that is gone and match
    /// the one that took its place.
    pub shown_id: String,
    /// The key's values (Node's `session.secrets`; for OKX the key, secret and passphrase), so
    /// every text that leaves the runtime has them removed. Wiped when the session goes.
    pub secrets: Vec<Zeroizing<String>>,
    /// False once a lost sync was reported and its agents paused; a successful sync sets it again.
    pub was_healthy: bool,
    /// When the current run of failed syncs began, and what the last one failed on. Agents pause
    /// only once the run outlasts the owner's grace period.
    pub failing: Option<SyncFailing>,
    /// Asks for an early sync when the exchange's private stream reports a change. Only held:
    /// dropping the session stops it.
    pub _account_watch: Option<AccountWatch>,
    /// The open positions the last successful sync saw, to notify what changed. None until the
    /// first sync, which only records them.
    pub positions_seen: Option<super::notify::PositionsSeen>,
    /// What its engine's store writes are checked against.
    pub link: Arc<SessionLink>,
    /// The key can move funds out of the account, as the connect found it.
    pub can_transfer: bool,
    /// The exchange could not report the key's permissions, which connect accepts only on Demo
    /// (see `permissions_unverified_warning`).
    pub permissions_unverified: bool,
}

/// Ties an engine's store writes to its session. Until the session registers, they are allowed
/// while its account has not changed since the connect began (see `Runtime::session_seq`);
/// once registered, only while it is still the account's session. So a sync or order still out
/// on OKX when its session is replaced or removed never writes over its successor's rows.
pub(super) struct SessionLink {
    pub account_id: String,
    pub epoch: u64,
    pub registered: AtomicBool,
    refused: AtomicBool,
}

impl SessionLink {
    pub(super) fn new(account_id: &str, epoch: u64) -> Arc<Self> {
        Arc::new(SessionLink {
            account_id: account_id.to_string(),
            epoch,
            registered: AtomicBool::new(false),
            refused: AtomicBool::new(false),
        })
    }
}

/// A new [`ExchangeSession::shown_id`].
pub(super) fn new_shown_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

impl ExchangeSession {
    fn retire(self) -> Vec<UnsentOrder> {
        let unsent = self.engine.retire();
        self.armed.store(false, Ordering::SeqCst);
        unsent
    }
}

/// The exchange and environment an account trades on; `None` for paper.
pub(super) fn exchange_of(venue: &AccountVenue) -> Option<(ExchangeId, Environment)> {
    match venue {
        AccountVenue::Paper => None,
        AccountVenue::Exchange {
            exchange,
            environment,
        } => Some((exchange.clone(), *environment)),
    }
}

/// Node's `new OkxExecutionEngine({...})` for one account on `exchange`, trading through `venue`.
/// `live` is that exchange's own feed, so every order is checked against its own quotes, and the
/// store hands the engine that exchange's own contract specs. Arming is read through `armed`.
#[allow(clippy::too_many_arguments)]
pub(super) fn exchange_engine(
    runtime: WeakRuntimeHandle,
    account_id: &str,
    exchange: ExchangeId,
    environment: Environment,
    venue: Arc<dyn VenueAdapter>,
    now: Now,
    live: Arc<dyn LiveFeed>,
    armed: Arc<AtomicBool>,
    link: Arc<SessionLink>,
) -> Arc<ExchangeEngine> {
    ExchangeEngine::new(EngineDeps {
        account_id: account_id.to_string(),
        venue,
        store: Arc::new(ActorStore {
            runtime,
            link,
            exchange,
            environment,
        }),
        get_quote: Arc::new(move |symbol: &str| live.get_quote(symbol)),
        now,
        is_armed: Arc::new(move || armed.load(Ordering::SeqCst)),
        new_id: Arc::new(|prefix: &str| format!("{prefix}_{}", uuid::Uuid::new_v4())),
    })
}

impl Runtime {
    /// Node's `execution(accountId)`. An exchange account without a session cannot trade.
    pub fn execution(&self, account: &PaperAccount) -> Result<ExecutionTarget, ApiError> {
        let Some((exchange, _)) = exchange_of(&account.venue) else {
            return Ok(ExecutionTarget::Paper);
        };
        if let Some(session) = self.exchanges.get(&account.id) {
            return Ok(ExecutionTarget::Exchange(session.engine.clone()));
        }
        // OKX accounts predate plugins and keep their text, which sends the owner to Settings;
        // connecting there says the plugin is missing.
        if exchange != ExchangeId::okx() && self.plugins.manifest(&exchange).is_none() {
            return Err(ApiError::bad_request(needs_plugin(&exchange)));
        }
        Err(ApiError::bad_request(format!(
            "{} is not connected to {}. Enter its API key in Settings.",
            account.name,
            display_name(&exchange)
        )))
    }

    /// `execution(accountId)` by id. A missing account is Node's plain `Unknown account` (400).
    pub fn execution_target(&self, account_id: &str) -> Result<ExecutionTarget, ApiError> {
        let account = self
            .require_account(account_id)
            .map_err(|e| ApiError::bad_request(e.message()))?;
        self.execution(&account)
    }

    pub(super) fn exchange_session(&self, account_id: &str) -> Option<&ExchangeSession> {
        self.exchanges.get(account_id)
    }

    /// Keep the unsent orders until finalization succeeds, without keeping the old session alive.
    pub(super) fn retire_exchange_session(&mut self, account_id: &str) -> Result<(), EngineError> {
        if let Some(session) = self.exchanges.remove(account_id) {
            let unsent = session.retire();
            if !unsent.is_empty() {
                self.retired_unsent_orders
                    .entry(account_id.to_owned())
                    .or_default()
                    .extend(unsent);
            }
        }
        self.restore_retired_order(account_id)
    }

    /// An orderly shutdown loses every in-memory proof of non-dispatch, so the sessions
    /// are retired and those proofs written one last time. A proof that still cannot be
    /// saved is reported; its order stays lookup-only after the restart.
    pub(super) fn drain_unsent_orders_for_shutdown(&mut self) {
        let accounts: Vec<String> = self
            .exchanges
            .keys()
            .chain(self.retired_unsent_orders.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        for account_id in accounts {
            if let Err(error) = self.retire_exchange_session(&account_id) {
                tracing::warn!(
                    account = %account_id,
                    error = %self.redact(&error.to_string()),
                    "could not record unsent OKX orders before shutdown"
                );
            }
        }
    }

    pub(super) fn restore_retired_order(&mut self, account_id: &str) -> Result<(), EngineError> {
        if !self.retired_unsent_orders.contains_key(account_id) {
            return Ok(());
        }
        // Read first: a failed read must leave the orders queued for the next try.
        let account = self.engine().store().get_account(account_id)?;
        let exchange = account.map_or_else(ExchangeId::okx, |account| account.market());
        let Some(mut orders) = self.retired_unsent_orders.remove(account_id) else {
            return Ok(());
        };
        let count = orders.len();
        let mut failure = None;
        {
            let specs = self.account_specs(account_id);
            let rows = Rows {
                store: self.engine().store(),
                instruments: &specs,
                removed: &self.closed_pairs(&exchange),
            };
            let now = (self.exchange_clock)();
            orders.retain(|order| match order.finalize(&rows, account_id, now) {
                Ok(_) => false,
                Err(error) => {
                    failure.get_or_insert(error);
                    true
                }
            });
        }
        if orders.len() < count {
            self.invalidate(&[Topic::Orders]);
        }
        if !orders.is_empty() {
            self.retired_unsent_orders
                .insert(account_id.to_owned(), orders);
        }
        failure.map_or(Ok(()), Err)
    }

    /// Whether the session `link` belongs to may still write to the store (see [`SessionLink`]).
    fn session_current(&self, link: &Arc<SessionLink>) -> bool {
        if link.registered.load(Ordering::SeqCst) {
            self.exchanges
                .get(&link.account_id)
                .is_some_and(|session| Arc::ptr_eq(&session.link, link))
        } else {
            !self.session_changed_since(&link.account_id, link.epoch)
        }
    }

    /// The engine behind a target, for work that runs off the task (agent cycles). It holds no
    /// strong handle, so it never keeps a stopped runtime alive.
    pub(super) fn engine_for(&self, target: ExecutionTarget) -> Arc<dyn ExecutionEngine> {
        let runtime = self
            .handle
            .clone()
            .expect("the handle is set before the task starts");
        execution_engine(runtime, target)
    }
}

fn execution_engine(
    runtime: WeakRuntimeHandle,
    target: ExecutionTarget,
) -> Arc<dyn ExecutionEngine> {
    match target {
        ExecutionTarget::Paper => Arc::new(PaperExecution { runtime }),
        ExecutionTarget::Exchange(engine) => Arc::new(ExchangeExecution { engine, runtime }),
    }
}

impl RuntimeHandle {
    pub fn engine_for(&self, target: ExecutionTarget) -> Arc<dyn ExecutionEngine> {
        execution_engine(self.downgrade(), target)
    }

    /// Resolves the engine for an account (404 `Unknown account` when it is gone).
    pub async fn execution(&self, account_id: &str) -> Result<Arc<dyn ExecutionEngine>, ApiError> {
        let id = account_id.to_string();
        let target = self
            .call(move |runtime| {
                let account = runtime.require_account(&id)?;
                runtime.execution(&account)
            })
            .await??;
        Ok(self.engine_for(target))
    }

    /// A handle that does not keep the runtime alive: what an OKX engine, itself owned by the
    /// runtime, holds to reach the store.
    pub(super) fn downgrade(&self) -> WeakRuntimeHandle {
        WeakRuntimeHandle {
            commands: self.commands.downgrade(),
            events: self.events.clone(),
        }
    }
}

/// See [`RuntimeHandle::downgrade`].
#[derive(Clone)]
pub(super) struct WeakRuntimeHandle {
    pub(super) commands: mpsc::WeakSender<Command>,
    pub(super) events: broadcast::Sender<mochi_domain::ServerEvent>,
}

/// Listens for a session's `account_update` events and asks for an early sync on each. It holds
/// the venue, not the runtime, and stops when the session drops it.
pub(super) struct AccountWatch(tokio::task::JoinHandle<()>);

impl Drop for AccountWatch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl AccountWatch {
    /// `None` when the plugin declares no private stream.
    pub(super) fn start(
        venue: &Arc<mochi_plugin_host::PluginVenue>,
        streams: bool,
        runtime: WeakRuntimeHandle,
    ) -> Option<AccountWatch> {
        if !streams {
            return None;
        }
        let venue = venue.clone();
        Some(AccountWatch(tokio::spawn(async move {
            loop {
                venue.account_update().await;
                if runtime.call(|r| r.request_sync()).await.is_err() {
                    break;
                }
            }
        })))
    }
}

impl WeakRuntimeHandle {
    pub(super) fn upgrade(&self) -> Option<RuntimeHandle> {
        Some(RuntimeHandle {
            commands: self.commands.upgrade()?,
            events: self.events.clone(),
        })
    }

    /// Runs `work` on the task, or answers 503 when the runtime has stopped.
    pub(super) async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Runtime) -> T + Send + 'static,
    ) -> Result<T, ApiError> {
        match self.upgrade() {
            Some(runtime) => runtime.call(work).await,
            None => Err(stopped()),
        }
    }
}

/// The store as the runtime task owns it. Each piece of work runs there, alone, and only while
/// the engine's session is current, checked in the same step as the write.
pub(super) struct ActorStore {
    pub runtime: WeakRuntimeHandle,
    pub link: Arc<SessionLink>,
    /// The exchange whose contract specs the engine sizes and books by.
    pub exchange: ExchangeId,
    /// The account's environment: Demo and real accounts complete a partial listing from their
    /// own bracket reads.
    pub environment: Environment,
}

impl StoreAccess for ActorStore {
    fn run(&self, work: StoreWork) -> VenueFuture<'static, ()> {
        let runtime = self.runtime.upgrade();
        let link = self.link.clone();
        let exchange = self.exchange.clone();
        let environment = self.environment;
        Box::pin(async move {
            if let Some(runtime) = runtime {
                // A runtime that stopped, or a session no longer current, drops the work unrun;
                // the engine reports it.
                let _ = runtime
                    .call(move |runtime| {
                        if !runtime.session_current(&link) {
                            link.refused.store(true, Ordering::SeqCst);
                            return;
                        }
                        let specs = runtime.environment_specs(&exchange, environment);
                        work(&Rows {
                            store: runtime.engine().store(),
                            instruments: &specs,
                            removed: &runtime.closed_pairs(&exchange),
                        })
                    })
                    .await;
            }
        })
    }

    fn refusal(&self) -> Option<String> {
        self.link.refused.load(Ordering::SeqCst).then(|| {
            format!(
                "This {} session was replaced or disconnected, so its result was not recorded",
                display_name(&self.exchange)
            )
        })
    }
}

struct PaperExecution {
    runtime: WeakRuntimeHandle,
}

impl ExecutionEngine for PaperExecution {
    fn place_order(&self, request: OrderRequest) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        Box::pin(async move {
            self.runtime
                .call(move |r| {
                    // Again after the caller's check, in the step that places it: the owner can
                    // remove the pair in between.
                    if request.reduce_only != Some(true) {
                        let account = r.require_account(&request.account_id)?;
                        let elsewhere = account.market() != ExchangeId::okx();
                        // A replay of another exchange keeps the pairs it was loaded with, as in
                        // `assert_tradable_on`.
                        if !(elsewhere && account.source == DataSource::Replay) {
                            r.assert_offered_on(&account.market(), &request.symbol)?;
                        }
                        // A pair another exchange stopped listing keeps quotes for its exits only.
                        if elsewhere {
                            r.assert_listed_on(&account, &request.symbol)?;
                        }
                    }
                    r.engine_mut()
                        .place_order(request)
                        .map_err(|e| r.api_error(e))
                })
                .await?
        })
    }

    /// A paper account has no ceilings that could change under the order.
    fn place_sized_order(
        &self,
        request: OrderRequest,
        _risk_pct: f64,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        self.place_order(request)
    }

    fn cancel_order(&self, order_id: String) -> BoxFuture<'_, Result<(), ApiError>> {
        Box::pin(async move {
            self.runtime
                .call(move |r| {
                    r.engine_mut()
                        .cancel_order(&order_id)
                        .map_err(|e| r.api_error(e))
                })
                .await?
        })
    }

    fn close_position(
        &self,
        account_id: String,
        symbol: String,
        fraction: f64,
        client_order_id: String,
        position: Option<ClosePosition>,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        Box::pin(async move {
            self.runtime
                .call(move |r| {
                    if let Some(ClosePosition { id, agreed }) = position {
                        let store = r.engine().store();
                        if let Some(order) = store
                            .get_order_by_client_id(&account_id, &client_order_id)
                            .map_err(|e| r.api_error(e))?
                        {
                            let fills = store
                                .list_fills_by_order(&order.id)
                                .map_err(|e| r.api_error(e))?;
                            return Ok(OrderResult {
                                order,
                                fills,
                                duplicate: true,
                            });
                        }
                        let positions = r
                            .engine()
                            .position_views(&account_id)
                            .map_err(|e| r.api_error(e))?;
                        let same_size = |held: &str| {
                            agreed.as_deref().is_none_or(|agreed| {
                                matches!((Dec::parse(held), Dec::parse(agreed)),
                                    (Ok(held), Ok(agreed)) if held.eq_value(&agreed))
                            })
                        };
                        if !positions
                            .iter()
                            .map(|p| &p.position)
                            .any(|p| p.id == id && p.symbol == symbol && same_size(&p.quantity))
                        {
                            return Err(ApiError::conflict(
                                "The selected position has changed. Refresh and try again.",
                            ));
                        }
                    }
                    r.engine_mut()
                        .close_position(&account_id, &symbol, fraction, &client_order_id)
                        .map_err(|e| r.api_error(e))
                })
                .await?
        })
    }

    fn positions(&self, account_id: String) -> BoxFuture<'_, Result<Vec<PositionView>, ApiError>> {
        Box::pin(async move {
            self.runtime
                .call(move |r| {
                    r.engine()
                        .position_views(&account_id)
                        .map_err(|e| r.api_error(e))
                })
                .await?
        })
    }

    fn open_orders(&self, account_id: String) -> BoxFuture<'_, Result<Vec<Order>, ApiError>> {
        Box::pin(async move {
            self.runtime
                .call(move |r| {
                    r.engine()
                        .open_orders(&account_id)
                        .map_err(|e| r.api_error(e))
                })
                .await?
        })
    }

    fn balance(&self, account_id: String) -> BoxFuture<'_, Result<AccountBalance, ApiError>> {
        Box::pin(async move {
            self.runtime
                .call(move |r| {
                    r.engine()
                        .balance_of(&account_id)
                        .map_err(|e| r.api_error(e))
                })
                .await?
        })
    }

    fn daily_risk(&self, account_id: String) -> BoxFuture<'_, Result<DailyRisk, ApiError>> {
        Box::pin(async move {
            self.runtime
                .call(move |r| {
                    r.engine()
                        .daily_risk(&account_id)
                        .map_err(|e| r.api_error(e))
                })
                .await?
        })
    }

    fn set_protection(
        &self,
        account_id: String,
        symbol: String,
        mut protection: Protection,
        meta: ProtectionMeta,
    ) -> BoxFuture<'_, Result<ProtectionResult, ProtectionFailure>> {
        Box::pin(async move {
            // A paper change is one transaction: it is never refused part-way. A kept trailing
            // stop is read in the same runtime step.
            let result = self
                .runtime
                .call(move |r| {
                    let current = r
                        .engine()
                        .protection_of(&account_id, &symbol)
                        .map_err(|e| r.api_error(e))?;
                    protection.trailing_stages = match &meta.stages {
                        Some(plans) => r
                            .engine()
                            .stages_by_hand(&account_id, &symbol, plans)
                            .map_err(|e| r.api_error(e))?,
                        None if protection.trailing_stop.is_some() => Vec::new(),
                        None => current.trailing_stages,
                    };
                    if meta.keep_trailing {
                        protection.trailing_stop = current
                            .trailing_stop
                            .filter(|_| protection.trailing_stages.is_empty());
                    }
                    if meta.keep_take_profit {
                        protection.take_profit = current.take_profit;
                    }
                    r.engine_mut()
                        .set_protection(&account_id, &symbol, &protection)
                        .map_err(|e| r.api_error(e))
                })
                .await
                .map_err(ProtectionFailure::refused)?;
            result.map_err(ProtectionFailure::refused)
        })
    }

    fn protection_of(
        &self,
        account_id: String,
        symbol: String,
    ) -> BoxFuture<'_, Result<Protection, ApiError>> {
        Box::pin(async move {
            self.runtime
                .call(move |r| {
                    r.engine()
                        .protection_of(&account_id, &symbol)
                        .map_err(|e| r.api_error(e))
                })
                .await?
        })
    }
}

struct ExchangeExecution {
    engine: Arc<ExchangeEngine>,
    runtime: WeakRuntimeHandle,
}

impl ExchangeExecution {
    /// A thrown engine error, as Node's handler answers it: 400, secrets removed on the task,
    /// the exchange keys included.
    async fn refused(&self, error: EngineError) -> ApiError {
        let not_dispatched = matches!(error, EngineError::RefusedBeforeDispatch(_));
        let text = error.to_string();
        match self.runtime.call(move |r| r.api_error(text)).await {
            Ok(error) if not_dispatched => ApiError::not_dispatched(error.message()),
            Ok(error) | Err(error) => error,
        }
    }

    async fn answer<T>(&self, result: Result<T, EngineError>) -> Result<T, ApiError> {
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(self.refused(error).await),
        }
    }

    /// An order submit. A fill whose stop could not be placed is on the account's status at once,
    /// so the web app hears of it now rather than at the next sync.
    async fn submit(
        &self,
        submit: impl std::future::Future<Output = Result<OrderResult, EngineError>>,
    ) -> Result<OrderResult, ApiError> {
        let before = self.engine.unprotected_fills();
        let result = submit.await;
        self.tell_if_unprotected_changed(before).await;
        self.answer(result).await
    }

    /// Refuses trailing stages where the account cannot have them, before anything is sent.
    async fn allow_stages(&self, account_id: &str) -> Result<(), ApiError> {
        let id = account_id.to_string();
        match self
            .runtime
            .call(move |r| r.stages_refusal_of(&id))
            .await??
        {
            Some(refusal) => Err(ApiError::bad_request(refusal)),
            None => Ok(()),
        }
    }

    /// Invalidates the exchange status when a submit or a protection edit changed the fills
    /// without a working stop (`before` is the list it started from), so the account row's
    /// warning shows or clears now rather than at the next sync.
    async fn tell_if_unprotected_changed(&self, before: Vec<UnprotectedFill>) {
        if self.engine.unprotected_fills() != before {
            // A runtime that stopped has no web app to tell.
            let _ = self
                .runtime
                .call(|r| r.invalidate(&[Topic::Exchange]))
                .await;
        }
    }
}

impl ExecutionEngine for ExchangeExecution {
    fn place_order(&self, request: OrderRequest) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        Box::pin(async move {
            // The risk engine refuses these first; an entry must never go out without its exits.
            if !request.trailing_stages.is_empty() {
                self.allow_stages(&request.account_id).await?;
            }
            self.submit(self.engine.place_order(request)).await
        })
    }

    fn place_sized_order(
        &self,
        request: OrderRequest,
        risk_pct: f64,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        Box::pin(async move {
            // As in `place_order`.
            if !request.trailing_stages.is_empty() {
                self.allow_stages(&request.account_id).await?;
            }
            self.submit(self.engine.place_sized_order(request, risk_pct))
                .await
        })
    }

    fn reduce_position(
        &self,
        request: OrderRequest,
        position_id: String,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        Box::pin(async move {
            self.submit(self.engine.reduce_position(request, position_id))
                .await
        })
    }

    fn close_agent_position(
        &self,
        request: OrderRequest,
        position_id: String,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        Box::pin(async move {
            self.answer(self.engine.close_agent_position(request, position_id).await)
                .await
        })
    }

    fn cancel_order(&self, order_id: String) -> BoxFuture<'_, Result<(), ApiError>> {
        Box::pin(async move { self.answer(self.engine.cancel_order(&order_id).await).await })
    }

    fn close_position(
        &self,
        account_id: String,
        symbol: String,
        fraction: f64,
        client_order_id: String,
        position: Option<ClosePosition>,
    ) -> BoxFuture<'_, Result<OrderResult, ApiError>> {
        Box::pin(async move {
            let position = position.ok_or_else(|| {
                let name = self.engine.venue_name();
                ApiError::bad_request(format!(
                    "Select {} {name} position to close.",
                    super::plugins::article(name).to_ascii_lowercase()
                ))
            })?;
            let result = self
                .engine
                .close_selected_position(
                    &account_id,
                    &symbol,
                    fraction,
                    &client_order_id,
                    Some(&position.id),
                    position.agreed.as_deref(),
                )
                .await;
            self.answer(result).await
        })
    }

    fn positions(&self, _account_id: String) -> BoxFuture<'_, Result<Vec<PositionView>, ApiError>> {
        Box::pin(async move { Ok(self.engine.positions()) })
    }

    fn open_orders(&self, account_id: String) -> BoxFuture<'_, Result<Vec<Order>, ApiError>> {
        Box::pin(async move {
            self.answer(self.engine.open_orders(&account_id).await)
                .await
        })
    }

    fn balance(&self, _account_id: String) -> BoxFuture<'_, Result<AccountBalance, ApiError>> {
        Box::pin(async move { self.answer(self.engine.balance()).await })
    }

    fn daily_risk(&self, account_id: String) -> BoxFuture<'_, Result<DailyRisk, ApiError>> {
        Box::pin(async move { self.answer(self.engine.daily_risk(&account_id).await).await })
    }

    fn set_protection(
        &self,
        account_id: String,
        symbol: String,
        protection: Protection,
        meta: ProtectionMeta,
    ) -> BoxFuture<'_, Result<ProtectionResult, ProtectionFailure>> {
        Box::pin(async move {
            // Stages asked for, not those a change leaves in place. Removing them is always
            // allowed.
            if meta.stages.as_ref().is_some_and(|s| !s.is_empty()) {
                self.allow_stages(&account_id)
                    .await
                    .map_err(ProtectionFailure::refused)?;
            }
            // An edit can place a stop that covers an unprotected fill, or have one refused.
            let before = self.engine.unprotected_fills();
            let result = self
                .engine
                .set_protection_order(
                    &account_id,
                    &symbol,
                    protection,
                    mochi_exchange::engine::ProtectionOrderOptions {
                        retain: mochi_exchange::engine::ProtectionRetention {
                            trailing_stop: meta.keep_trailing,
                            take_profit: meta.keep_take_profit,
                        },
                        stages: meta.stages,
                        agent_id: meta.agent_id,
                        decision_id: meta.decision_id,
                        checked: meta.checked,
                    },
                )
                .await;
            self.tell_if_unprotected_changed(before).await;
            match result {
                Ok(result) => Ok(result),
                Err(error) => {
                    let after = match &error {
                        EngineError::ProtectionChange { after, .. } => after.as_deref().cloned(),
                        _ => None,
                    };
                    Err(ProtectionFailure {
                        error: self.refused(error).await,
                        after,
                    })
                }
            }
        })
    }

    fn protection_of(
        &self,
        _account_id: String,
        symbol: String,
    ) -> BoxFuture<'_, Result<Protection, ApiError>> {
        Box::pin(async move { Ok(self.engine.protection_of(&symbol)) })
    }
}

/// Seams for this crate's own tests, behind the `test-seams` feature so a production build has
/// no way to a session that skipped the connect checks.
#[cfg(feature = "test-seams")]
impl RuntimeHandle {
    /// What a session's `account_update` does: the next live tick syncs early.
    #[doc(hidden)]
    pub async fn request_sync_for_test(&self) -> Result<(), ApiError> {
        self.call(|r| r.request_sync()).await
    }

    /// Keeps automatic exchange syncs from consuming the reads a test has staged.
    #[doc(hidden)]
    pub async fn suspend_periodic_okx_sync_for_test(&self) -> Result<(), ApiError> {
        self.call(|r| {
            r.last_exchange_sync_at =
                Some(tokio::time::Instant::now() + std::time::Duration::from_secs(3600));
        })
        .await
    }

    /// Opens a session on its exchange's plugin for an existing exchange account and runs its
    /// first full sync, with none of the connect checks. `credentials` are the plugin's
    /// credential fields.
    #[doc(hidden)]
    pub async fn attach_okx_for_test(
        &self,
        account_id: &str,
        credentials: impl Into<std::collections::BTreeMap<String, Zeroizing<String>>>,
        armed: bool,
    ) -> Result<(), ApiError> {
        let credentials = credentials.into();
        let id = account_id.to_string();
        let (exchange, environment, plugin, now, live, epoch) = self
            .call(move |r| {
                let account = r.require_account(&id)?;
                let (exchange, environment) = exchange_of(&account.venue)
                    .ok_or_else(|| ApiError::bad_request("Not an exchange account"))?;
                let plugin = r.plugins.venue(&exchange)?;
                r.restore_retired_order(&id)
                    .map_err(|error| r.api_error(error))?;
                Ok((
                    exchange.clone(),
                    environment,
                    plugin,
                    r.exchange_clock.clone(),
                    r.exchange_feed(&exchange),
                    r.session_seq,
                ))
            })
            .await??;
        let (supervisor, manifest) = plugin;
        let secrets = credentials.values().cloned().collect();
        let streams = manifest.capabilities.account_stream;
        let venue = PluginVenue::open(supervisor, manifest, environment, credentials)
            .await
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        let venue = Arc::new(venue);
        let account_watch = AccountWatch::start(&venue, streams, self.downgrade());
        let flag = Arc::new(AtomicBool::new(armed));
        let link = SessionLink::new(account_id, epoch);
        let engine = exchange_engine(
            self.downgrade(),
            account_id,
            exchange.clone(),
            environment,
            venue,
            now,
            live,
            flag.clone(),
            link.clone(),
        );
        if let Err(error) = engine.sync_before_registration().await {
            let text = error.to_string();
            return Err(self.call(move |r| r.api_error(text)).await?);
        }
        let id = account_id.to_string();
        self.call(move |r| {
            let session = ExchangeSession {
                engine,
                exchange,
                environment,
                armed: flag,
                shown_id: new_shown_id(),
                secrets,
                was_healthy: true,
                failing: None,
                _account_watch: account_watch,
                positions_seen: None,
                link: link.clone(),
                can_transfer: false,
                permissions_unverified: false,
            };
            r.bump_session(&id);
            r.retire_exchange_session(&id)
                .map_err(|error| r.api_error(error))?;
            link.registered.store(true, Ordering::SeqCst);
            r.exchanges.insert(id, session);
            Ok(())
        })
        .await?
    }

    /// The latest quote of `symbol` in the live feed of exchange `id` (OKX's, or the one its
    /// plugin runs for its accounts), as that exchange's engines see it.
    #[doc(hidden)]
    pub async fn exchange_quote_for_test(
        &self,
        id: &str,
        symbol: &str,
    ) -> Result<Option<mochi_domain::Quote>, ApiError> {
        let exchange =
            ExchangeId::new(id).ok_or_else(|| ApiError::bad_request("No such exchange"))?;
        let symbol = symbol.to_string();
        self.call(move |r| {
            r.exchange_feed_if_running(&exchange)
                .and_then(|feed| feed.get_quote(&symbol))
        })
        .await
    }

    /// An account's saved key in plain text, opened with the unlocked vault's data key.
    #[doc(hidden)]
    pub async fn open_saved_key_for_test(&self, account_id: &str) -> Option<String> {
        let id = account_id.to_string();
        self.call(move |r| {
            let key = r.data_key()?;
            let sealed = mochi_store::list_sealed_exchange_credentials(r.connection())
                .ok()?
                .into_iter()
                .find(|(saved, _)| *saved == id)?
                .1;
            mochi_vault::open(key, &sealed, &mochi_vault::exchange_context(&id)).ok()
        })
        .await
        .ok()
        .flatten()
    }

    /// Arms or disarms a session without the phrase.
    #[doc(hidden)]
    pub async fn set_armed_for_test(&self, account_id: &str, armed: bool) -> Result<(), ApiError> {
        let id = account_id.to_string();
        self.call(move |r| {
            if let Some(session) = r.exchanges.get(&id) {
                session.armed.store(armed, Ordering::SeqCst);
            }
        })
        .await
    }

    /// Runs one full OKX sync for a connected account, outside the sync loop.
    #[doc(hidden)]
    pub async fn sync_okx_for_test(&self, account_id: &str) -> Result<(), ApiError> {
        let id = account_id.to_string();
        let engine = self
            .call(move |r| r.exchange_session(&id).map(|s| s.engine.clone()))
            .await?
            .ok_or_else(|| ApiError::bad_request("Connect this account first"))?;
        // The history pass too, awaited here so a test sees what it read.
        match engine.sync().await {
            Ok(()) => {
                let _ = engine.sync_position_history().await;
                Ok(())
            }
            Err(error) => {
                let text = error.to_string();
                Err(self.call(move |r| r.api_error(text)).await?)
            }
        }
    }
}
