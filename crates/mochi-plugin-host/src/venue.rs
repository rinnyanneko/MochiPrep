//! One exchange account as a `VenueAdapter` over its plugin's session. The engine above it keeps
//! every safety rule; this only carries calls. The sync methods come from the manifest, so the
//! engine never waits on the plugin for them.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use mochi_domain::Environment;
use mochi_exchange::ids::{to_algo_cl_ord_id, to_cl_ord_id};
use mochi_exchange::venue::{
    AlgoKind, AttachedRef, BoxFuture, Capabilities, VenueAccountConfig, VenueAdapter, VenueAlgo,
    VenueBalance, VenueBill, VenueCancelAlgo, VenueClosedPosition, VenueContract, VenueError,
    VenueFill, VenueOrder, VenuePlaceAlgo, VenuePlaceOrder, VenuePosition,
};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::messages::{Event, Request, VenueCall, WireError};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{broadcast, Mutex};
use zeroize::Zeroizing;

use crate::link::{CallError, PluginLink};
use crate::supervisor::Supervisor;

/// Every venue call's limit: longer than the plugin's own HTTP timeout, so its answer, an error
/// included, arrives first.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How often [`PluginVenue::account_update`] checks it still listens to the current session.
const SESSION_RECHECK: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Session {
    link: Arc<PluginLink>,
    id: u64,
}

pub struct PluginVenue {
    supervisor: Arc<Supervisor>,
    manifest: Manifest,
    environment: Environment,
    /// Kept to reopen the session after the plugin restarts.
    credentials: BTreeMap<String, Zeroizing<String>>,
    session: Mutex<Option<Session>>,
}

impl PluginVenue {
    /// Opens a session on the plugin with `credentials`, the manifest's credential fields.
    pub async fn open(
        supervisor: Arc<Supervisor>,
        manifest: Manifest,
        environment: Environment,
        credentials: BTreeMap<String, Zeroizing<String>>,
    ) -> Result<PluginVenue, VenueError> {
        let venue = PluginVenue {
            supervisor,
            manifest,
            environment,
            credentials,
            session: Mutex::new(None),
        };
        venue.ready().await?;
        Ok(venue)
    }

    /// The session to send on, within [`CALL_TIMEOUT`]. Nothing has been sent when this fails,
    /// so every failure is `Invalid`, never `Unknown`: a plugin that cannot be started, has
    /// crashed, or restarts too slowly refuses the call instead of leaving it in doubt.
    async fn ready(&self) -> Result<Session, VenueError> {
        match tokio::time::timeout(CALL_TIMEOUT, self.session()).await {
            Ok(session) => session,
            Err(_) => Err(self.not_running()),
        }
    }

    /// The open session, reopened on a new plugin when the one it was on stopped.
    async fn session(&self) -> Result<Session, VenueError> {
        let mut current = self.session.lock().await;
        if let Some(session) = current.as_ref().filter(|s| !s.link.is_stopped()) {
            return Ok(session.clone());
        }
        *current = None;
        let link = self.supervisor.link().await.map_err(|error| {
            // Already masked by the link and the supervisor's redactor.
            tracing::warn!("The {} plugin is not running: {error}", self.manifest.name);
            self.not_running()
        })?;
        for value in self.credentials.values() {
            link.add_secret(value.clone());
        }
        // Plain strings only for the request, which the link wipes once written.
        let credentials = self
            .credentials
            .iter()
            .map(|(name, value)| (name.clone(), value.to_string()))
            .collect();
        let open = Request::OpenSession {
            environment: self.environment,
            credentials,
        };
        let answer = link
            .call(open, CALL_TIMEOUT)
            .await
            .map_err(|error| match error {
                // The plugin's own refusal, e.g. a missing field, keeps its text, masked.
                CallError::Wire(error) => VenueError::Invalid(masked(&link, error).to_string()),
                CallError::TimedOut | CallError::Stopped => self.not_running(),
            })?;
        let id = answer
            .get("session")
            .and_then(Value::as_u64)
            .ok_or_else(|| VenueError::Invalid(self.unreadable_text()))?;
        let session = Session { link, id };
        *current = Some(session.clone());
        Ok(session)
    }

    /// Waits until the plugin says this account changed: an `account_update` event for the
    /// current session. A plugin without a private stream never says so, and this stays pending,
    /// which is harmless: the core still syncs on its own schedule. Events missed because the
    /// listener fell behind count as one. It opens no session itself: a sync does.
    pub async fn account_update(&self) {
        loop {
            let current = self.session.lock().await.clone();
            let Some(session) = current.filter(|s| !s.link.is_stopped()) else {
                tokio::time::sleep(SESSION_RECHECK).await;
                continue;
            };
            let mut events = session.link.events();
            // A fixed deadline, checked after every event too: while events keep arriving the
            // timeout never fires, and a busy stream must not put the check off.
            let mut recheck = tokio::time::Instant::now() + SESSION_RECHECK;
            loop {
                match tokio::time::timeout_at(recheck, events.recv()).await {
                    Ok(Ok(Event::AccountUpdate { session: id })) if id == session.id => return,
                    Ok(Ok(_)) => {}
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => return,
                    Ok(Err(broadcast::error::RecvError::Closed)) => break,
                    Err(_) => {}
                }
                if tokio::time::Instant::now() < recheck {
                    continue;
                }
                recheck = tokio::time::Instant::now() + SESSION_RECHECK;
                // Due: check the session is still this one (a restarted plugin or a reopened
                // session has a new id).
                let still = self.session.lock().await.as_ref().is_some_and(|s| {
                    s.id == session.id
                        && Arc::ptr_eq(&s.link, &session.link)
                        && !s.link.is_stopped()
                });
                if !still {
                    break;
                }
            }
        }
    }

    async fn call<T: DeserializeOwned>(&self, call: VenueCall) -> Result<T, VenueError> {
        let session = self.ready().await?;
        let request = Request::Venue {
            session: session.id,
            call: Box::new(call),
        };
        // From here the request may have reached the plugin, so a lost answer is `Unknown`.
        let answer = match session.link.call(request, CALL_TIMEOUT).await {
            Ok(answer) => answer,
            // The plugin lives but no longer has the session (its worker for it ended): nothing
            // was done. The next call opens a new one.
            Err(CallError::Wire(WireError::NoSession { .. })) => {
                let mut current = self.session.lock().await;
                if current
                    .as_ref()
                    .is_some_and(|s| s.id == session.id && Arc::ptr_eq(&s.link, &session.link))
                {
                    *current = None;
                }
                return Err(VenueError::Invalid(format!(
                    "The {} plugin had closed this account's session; try again",
                    self.manifest.name
                )));
            }
            Err(error) => return Err(self.call_error(&session.link, error)),
        };
        // Unreadable is unknown, not invalid: an order it answered may have been placed.
        serde_json::from_value(answer).map_err(|error| {
            tracing::warn!(
                "The {} plugin's answer could not be read: {}",
                self.manifest.name,
                session.link.mask(&error.to_string())
            );
            VenueError::Unknown(self.unreadable_text())
        })
    }

    fn call_error(&self, link: &PluginLink, error: CallError) -> VenueError {
        let name = &self.manifest.name;
        match error {
            CallError::Wire(error) => masked(link, error),
            CallError::TimedOut => {
                VenueError::Unknown(format!("The {name} plugin did not answer in time"))
            }
            CallError::Stopped => VenueError::Unknown(format!("The {name} plugin stopped")),
        }
    }

    fn not_running(&self) -> VenueError {
        VenueError::Invalid(format!("The {} plugin is not running", self.manifest.name))
    }

    /// The same text the link gives a reply it could not decode at all.
    fn unreadable_text(&self) -> String {
        format!(
            "The {} plugin sent an answer that could not be read",
            self.manifest.name
        )
    }
}

/// The plugin's error with every text it wrote masked by the link (the session secrets, then the
/// redactor): these texts are saved with orders and shown in the browser.
fn masked(link: &PluginLink, error: WireError) -> VenueError {
    match VenueError::from(error) {
        VenueError::Rejection {
            code,
            message,
            display,
            kind,
        } => VenueError::Rejection {
            code: link.mask(&code),
            message: link.mask(&message),
            display: link.mask(&display),
            kind,
        },
        VenueError::Unknown(text) => VenueError::Unknown(link.mask(&text)),
        VenueError::Invalid(text) => VenueError::Invalid(link.mask(&text)),
    }
}

/// The plugin drops the session's credentials once it is closed.
impl Drop for PluginVenue {
    fn drop(&mut self) {
        let Some(session) = self.session.get_mut().take() else {
            return;
        };
        if session.link.is_stopped() {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let close = Request::CloseSession {
                    session: session.id,
                };
                let _ = session.link.call(close, CALL_TIMEOUT).await;
            });
        }
    }
}

impl VenueAdapter for PluginVenue {
    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn account_config(&self) -> BoxFuture<'_, Result<VenueAccountConfig, VenueError>> {
        Box::pin(self.call(VenueCall::AccountConfig))
    }

    fn contract(&self, symbol: &str) -> BoxFuture<'_, Result<VenueContract, VenueError>> {
        Box::pin(self.call(VenueCall::Contract {
            symbol: symbol.to_string(),
        }))
    }

    fn balance(&self) -> BoxFuture<'_, Result<Option<VenueBalance>, VenueError>> {
        Box::pin(self.call(VenueCall::Balance))
    }

    fn positions(&self) -> BoxFuture<'_, Result<Vec<VenuePosition>, VenueError>> {
        Box::pin(self.call(VenueCall::Positions))
    }

    fn positions_history(
        &self,
        after: Option<i64>,
    ) -> BoxFuture<'_, Result<Vec<VenueClosedPosition>, VenueError>> {
        Box::pin(self.call(VenueCall::PositionsHistory { after }))
    }

    fn execution_history(
        &self,
        after: Option<u64>,
    ) -> BoxFuture<'_, Result<Vec<VenueBill>, VenueError>> {
        Box::pin(self.call(VenueCall::ExecutionHistory { after }))
    }

    fn recent_fills(&self, symbol: &str) -> BoxFuture<'_, Result<Vec<VenueFill>, VenueError>> {
        Box::pin(self.call(VenueCall::RecentFills {
            symbol: symbol.to_string(),
        }))
    }

    fn set_leverage(&self, symbol: &str, leverage: u32) -> BoxFuture<'_, Result<(), VenueError>> {
        Box::pin(self.call(VenueCall::SetLeverage {
            symbol: symbol.to_string(),
            leverage,
        }))
    }

    fn place_order(&self, order: VenuePlaceOrder) -> BoxFuture<'_, Result<String, VenueError>> {
        Box::pin(self.call(VenueCall::PlaceOrder { order }))
    }

    fn get_order(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> BoxFuture<'_, Result<Option<VenueOrder>, VenueError>> {
        Box::pin(self.call(VenueCall::GetOrder {
            symbol: symbol.to_string(),
            client_order_id: client_order_id.to_string(),
        }))
    }

    fn cancel_order(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> BoxFuture<'_, Result<(), VenueError>> {
        Box::pin(self.call(VenueCall::CancelOrder {
            symbol: symbol.to_string(),
            client_order_id: client_order_id.to_string(),
        }))
    }

    fn place_algo(&self, algo: VenuePlaceAlgo) -> BoxFuture<'_, Result<String, VenueError>> {
        Box::pin(self.call(VenueCall::PlaceAlgo { algo }))
    }

    fn pending_algos(&self, kind: AlgoKind) -> BoxFuture<'_, Result<Vec<VenueAlgo>, VenueError>> {
        Box::pin(self.call(VenueCall::PendingAlgos { kind }))
    }

    fn get_algo(
        &self,
        client_algo_id: &str,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>> {
        Box::pin(self.call(VenueCall::GetAlgo {
            client_algo_id: client_algo_id.to_string(),
            attached: None,
        }))
    }

    /// The `attached` hint goes only to a plugin whose manifest says its exchange names attached
    /// legs itself: a plugin built before the field never receives it.
    fn get_attached_algo(
        &self,
        client_algo_id: &str,
        attached: AttachedRef,
    ) -> BoxFuture<'_, Result<Option<VenueAlgo>, VenueError>> {
        let attached = (!self.manifest.capabilities.attached_algo_ids).then_some(attached);
        Box::pin(self.call(VenueCall::GetAlgo {
            client_algo_id: client_algo_id.to_string(),
            attached,
        }))
    }

    fn capabilities(&self) -> Capabilities {
        self.manifest.capabilities.clone()
    }

    fn cancel_algos(&self, items: Vec<VenueCancelAlgo>) -> BoxFuture<'_, Result<(), VenueError>> {
        Box::pin(self.call(VenueCall::CancelAlgos { items }))
    }

    fn client_order_id(&self, order_id: &str) -> String {
        to_cl_ord_id(order_id)
    }

    fn client_algo_id(&self, order_id: &str) -> String {
        to_algo_cl_ord_id(order_id)
    }

    fn instrument_id(&self, symbol: &str) -> String {
        self.manifest.instrument_ids.apply(symbol)
    }

    fn recent_fills_page(&self) -> usize {
        self.manifest.pages.recent_fills
    }

    fn execution_history_page(&self) -> usize {
        self.manifest.pages.execution_history
    }

    fn positions_history_page(&self) -> usize {
        self.manifest.pages.positions_history
    }
}
