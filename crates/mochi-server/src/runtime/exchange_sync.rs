//! Keeping exchange accounts in step with OKX: the sync every 5 s inside the live tick, which
//! pauses agents when sync stays lost past the owner's grace period, and unlock's reconnect of
//! saved keys.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use mochi_core::paper::PaperStore;
use mochi_domain::{default_live_limits, AccountVenue, ExchangeId, ServerEvent, ToastLevel, Topic};
use mochi_exchange::engine::{EngineError, ExchangeEngine};
use mochi_exchange::http::TIMEOUT_TEXT;
use mochi_exchange::venue::VenueError;
use mochi_plugin_protocol::manifest::Manifest;
use mochi_vault::{exchange_context, open, DataKey};
use serde::Deserialize;
use zeroize::{Zeroize, Zeroizing};

use super::exchange::{saved_name, BoundTo, ExchangeConnect};
use super::execution::{exchange_of, ExchangeSession, SyncFailing, WeakRuntimeHandle};
use super::notify_message::Message;
use super::plugins::display_name;
use super::{Command, Runtime, RuntimeHandle};
use crate::error::ApiError;

/// Node's `EXCHANGE_SYNC_MS`.
pub(super) const EXCHANGE_SYNC: Duration = Duration::from_secs(5);
/// The least time between two sync passes when a private stream asks for one: its updates come
/// in bursts, and each pass reads the whole account over REST.
pub(super) const EARLY_SYNC_GAP: Duration = Duration::from_secs(1);

/// The owner's setting: how many seconds syncs may keep failing before an account's agents
/// pause. A dropped connection that comes back within it costs no pause, and no Resume.
pub const SYNC_GRACE_SETTING: &str = "exchangeSyncGraceSeconds";
/// One minute: rides out a router or Wi-Fi drop, while a longer outage still pauses.
pub const DEFAULT_SYNC_GRACE_SECONDS: u32 = 60;
pub const MAX_SYNC_GRACE_SECONDS: u32 = 3600;

/// Reads the grace period. An unreadable or out-of-range value falls back to the default: the
/// setting only delays a pause, and opening orders are refused while unsynced either way.
pub fn sync_grace_seconds(db: &rusqlite::Connection) -> u32 {
    match mochi_store::get_setting::<u32>(db, SYNC_GRACE_SETTING) {
        Ok(Some(seconds)) if seconds <= MAX_SYNC_GRACE_SECONDS => seconds,
        _ => DEFAULT_SYNC_GRACE_SECONDS,
    }
}

/// A failed sync: the text the owner is shown, a fixed name for its cause, and the exchange's
/// refusal code. Only the name and the code go to the operation log, which never holds upstream
/// error messages: the code alone is what tells a key bound to another IP from a deleted one.
#[derive(Clone, Debug)]
pub(super) struct SyncFailure {
    pub text: String,
    pub kind: &'static str,
    pub code: Option<String>,
}

impl SyncFailure {
    pub fn new(error: &EngineError) -> Self {
        SyncFailure {
            text: error.to_string(),
            kind: failure_kind(error),
            code: refusal_code(error),
        }
    }

    /// What the operation log says about this failure: the cause's name, and the code if any.
    pub fn cause(&self) -> String {
        match &self.code {
            Some(code) => format!("{}, code {code}", self.kind),
            None => self.kind.to_string(),
        }
    }

    /// The operation-log line for this failure on `exchange`.
    fn note(&self, exchange: &str) -> String {
        format!("exchange sync failed ({exchange}): {}", self.cause())
    }
}

/// The longest refusal code written to the operation log. Exchange codes are a few digits; a
/// longer one is not a code.
const MAX_CODE_LEN: usize = 16;

/// A refusal's code, when it looks like one: letters, digits, `-` and `_`, at most
/// [`MAX_CODE_LEN`] of them. The code comes from the plugin, so anything else is dropped rather
/// than written to the log.
fn refusal_code(error: &EngineError) -> Option<String> {
    let (EngineError::Venue(VenueError::Rejection { code, .. })
    | EngineError::LeverageSetup(VenueError::Rejection { code, .. })) = error
    else {
        return None;
    };
    let looks_like_a_code = !code.is_empty()
        && code.len() <= MAX_CODE_LEN
        && code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    looks_like_a_code.then(|| code.clone())
}

fn failure_kind(error: &EngineError) -> &'static str {
    match error {
        EngineError::Venue(VenueError::Unknown(text))
        | EngineError::LeverageSetup(VenueError::Unknown(text)) => {
            if text.contains(TIMEOUT_TEXT) {
                "timeout"
            } else if text.contains("fetch failed") {
                "network error"
            } else {
                "no answer"
            }
        }
        EngineError::Venue(VenueError::Rejection { .. })
        | EngineError::LeverageSetup(VenueError::Rejection { .. }) => "refused by the exchange",
        EngineError::Venue(VenueError::Invalid(_))
        | EngineError::LeverageSetup(VenueError::Invalid(_)) => "unreadable answer",
        EngineError::Store(_) => "local database error",
        EngineError::Stopped => "backend stopping",
        EngineError::SessionRetired => "session replaced",
        _ => "other error",
    }
}

/// How long a failing sync may last before its agents pause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Grace {
    /// The owner's setting: for the syncs the live tick runs.
    Owners,
    /// None: for the sync of a connect, where nothing was running smoothly to ride out.
    None,
}

/// What a sync pass changes in the web app, after each account.
const SYNCED: &[Topic] = &[
    Topic::Accounts,
    Topic::Positions,
    Topic::Orders,
    Topic::Exchange,
    Topic::Arena,
];

/// A saved key read back (for OKX, Node's `SavedOkxCredentials`): the environment, and the
/// credential fields under their saved names. Wiped when dropped.
#[derive(Deserialize)]
struct Saved {
    environment: AccountVenue,
    #[serde(flatten)]
    fields: HashMap<String, String>,
}

impl Drop for Saved {
    fn drop(&mut self) {
        for value in self.fields.values_mut() {
            value.zeroize();
        }
    }
}

impl Saved {
    /// The plugin's credential fields, by the names its manifest gives them. A key saved
    /// without one of them is refused, never sent short.
    fn credentials(
        &mut self,
        manifest: &Manifest,
    ) -> Result<BTreeMap<String, Zeroizing<String>>, ApiError> {
        let mut fields = BTreeMap::new();
        for field in &manifest.credential_fields {
            let Some(value) = self.fields.remove(&saved_name(&field.name)) else {
                return Err(ApiError::bad_request(format!(
                    "The saved key is missing its {}. Connect it again by hand.",
                    field.label
                )));
            };
            fields.insert(field.name.clone(), Zeroizing::new(value));
        }
        Ok(fields)
    }
}

/// Node's `syncExchanges`: one full sync per session, one after another. The work reaches the
/// runtime only through short calls, and holds no strong handle.
async fn sync_all(
    runtime: WeakRuntimeHandle,
    (pass, sessions): (u64, Vec<(String, Arc<ExchangeEngine>)>),
) {
    for (id, engine) in sessions {
        let result = engine
            .sync()
            .await
            .map_err(|error| SyncFailure::new(&error));
        if result.is_ok() {
            engine.spawn_position_history();
        }
        let Some(handle) = runtime.upgrade() else {
            return;
        };
        let _ = handle
            .call(move |r| r.after_sync(&id, &engine, result, pass, Grace::Owners))
            .await;
    }
}

impl RuntimeHandle {
    /// One sync pass now, as the live tick runs it every 5 s.
    pub async fn sync_exchanges(&self) -> Result<(), ApiError> {
        let sessions = self.call(|r| r.prepare_exchange_sync()).await?;
        sync_all(self.downgrade(), sessions).await;
        Ok(())
    }

    /// Node's unlock reconnect: each saved key, one after another, through every connect check.
    /// It never arms: a reconnected real account waits for the typed phrase. Returns the names of
    /// accounts that could not reconnect.
    ///
    /// `only`: just the accounts on that exchange, after its plugin was installed.
    pub(super) async fn reconnect_saved(
        &self,
        data_key: &DataKey,
        only: Option<&ExchangeId>,
    ) -> Result<Vec<String>, ApiError> {
        let saved = self
            .call(|r| {
                mochi_store::list_sealed_exchange_credentials(r.connection())
                    .map_err(|e| r.api_error(e))
            })
            .await??;
        let mut failed = Vec::new();
        for (account_id, _) in saved {
            let id = account_id.clone();
            let only = only.cloned();
            // The saved key is read again here, with the session count, in one step: an account
            // disconnected while an earlier one reconnected has no key left to use.
            let current = self
                .call(move |r| {
                    let account = r.engine().store().get_account(&id).ok().flatten();
                    let account = account.filter(|account| {
                        r.exchange_session(&id).is_none()
                            && only.as_ref().is_none_or(|only| {
                                exchange_of(&account.venue).is_some_and(|(e, _)| e == *only)
                            })
                    })?;
                    let sealed = mochi_store::list_sealed_exchange_credentials(r.connection())
                        .ok()?
                        .into_iter()
                        .find(|(saved_id, _)| *saved_id == id)?
                        .1;
                    // An account on an exchange without its plugin is reported, never connected,
                    // whatever its saved key says.
                    let manifest = match exchange_of(&account.venue) {
                        Some((exchange, _)) => r.plugins.venue(&exchange).map(|(_, m)| m),
                        None => Err(ApiError::bad_request("Not an exchange account")),
                    };
                    Some((account, sealed, manifest, r.session_seq))
                })
                .await?;
            // Gone, forgotten, or already connected by hand: nothing to reconnect.
            let Some((account, sealed, manifest, epoch)) = current else {
                continue;
            };
            let result = match manifest.and_then(|manifest| {
                read_saved(data_key, &sealed, &account_id)
                    .map(|saved| (saved, manifest))
                    .map_err(ApiError::bad_request)
            }) {
                // The key goes only to the plugin of the account's own exchange and environment:
                // a saved blob naming another is refused, never followed.
                Ok((saved, _)) if saved.environment != account.venue => Err(ApiError::bad_request(
                    "Its saved key is for a different exchange or environment. Connect it again in Settings.",
                )),
                Ok((mut saved, manifest)) => match saved.credentials(&manifest) {
                    Ok(fields) => {
                        let input = ExchangeConnect {
                            name: account.name.clone(),
                            environment: saved.environment.clone(),
                            fields,
                            limits: account
                                .live_limits
                                .clone()
                                .unwrap_or_else(default_live_limits),
                            remember: true,
                        };
                        let account = BoundTo::SavedKey(account_id.clone());
                        self.connect_now(input, Some(account), Some(epoch))
                            .await
                            .map(|_| ())
                    }
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                let name = account.name.clone();
                let text = error.message().to_string();
                let code = error.refusal_code().map(str::to_string);
                let cause = error
                    .log_cause()
                    .map_or_else(String::new, |cause| format!(": {cause}"));
                let id = account_id.clone();
                let exchange_id =
                    exchange_of(&account.venue).map_or_else(ExchangeId::okx, |(e, _)| e);
                let exchange = display_name(&exchange_id);
                // Disconnected, connected by hand or forgotten by the owner meanwhile: that is not
                // a failure to report.
                let reported = self
                    .call(move |r| {
                        if r.session_changed_since(&id, epoch) || r.exchange_session(&id).is_some()
                        {
                            return false;
                        }
                        // The operation log gets the fact and its cause, never the upstream text;
                        // the toast and the owner's channels get the text.
                        r.log_notes(&[format!(
                            "exchange reconnect failed ({}){cause}",
                            exchange_id.as_str()
                        )]);
                        let reason = r.redact(&text);
                        let message =
                            format!("{name}: could not reconnect to {exchange}. {reason}");
                        r.notify(super::notify::NotifyKind::ReconnectFailed, |words, at| {
                            Message::reconnect_failed(words, &name, &exchange, &reason, at)
                        });
                        r.notify_ip_refusal(&name, &exchange_id, code.as_deref(), &reason);
                        r.emit(ServerEvent::Toast {
                            level: ToastLevel::Error,
                            message,
                        });
                        true
                    })
                    .await?;
                if reported {
                    failed.push(account.name);
                }
            }
        }
        Ok(failed)
    }
}

/// Opens a saved key. Any failure fails that account only.
fn read_saved(data_key: &DataKey, sealed: &str, account_id: &str) -> Result<Saved, String> {
    let text = Zeroizing::new(
        open(data_key, sealed, &exchange_context(account_id)).map_err(|e| e.to_string())?,
    );
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// Ends the grace period of `session`'s failure run once it has lasted `grace`: marks the sync
/// lost and returns the last failure's text, so its agents pause now. Checked when a sync ends
/// and on every live tick, since one sync pass can take longer than the grace period.
fn overdue(
    session: &mut ExchangeSession,
    now: tokio::time::Instant,
    grace: Duration,
    notes: &mut Vec<String>,
) -> Option<String> {
    let failing = session.failing.as_ref()?;
    let failing_for = now.duration_since(failing.since);
    if !session.was_healthy || failing_for < grace {
        return None;
    }
    session.was_healthy = false;
    notes.push(format!(
        "exchange sync lost ({}) for {} s",
        session.exchange.as_str(),
        failing_for.as_secs()
    ));
    Some(failing.text.clone())
}

/// Updates `session`'s failure run with one sync's result, adding the operation-log lines it
/// calls for to `notes`. Returns the failure's text when the run has outlasted the grace period,
/// so its agents pause now; a run that did so pauses them even if this sync succeeded.
fn record_sync(
    session: &mut ExchangeSession,
    result: Result<(), SyncFailure>,
    now: tokio::time::Instant,
    grace: Duration,
    notes: &mut Vec<String>,
) -> (Option<String>, bool) {
    let exchange = session.exchange.as_str().to_string();
    let failure = match result {
        Ok(()) => {
            let lost = overdue(session, now, grace, notes);
            if let Some(failing) = session.failing.take() {
                let seconds = now.duration_since(failing.since).as_secs();
                notes.push(format!(
                    "exchange sync recovered ({exchange}) after {seconds} s"
                ));
            }
            session.was_healthy = true;
            return (lost, false);
        }
        Err(failure) => failure,
    };
    // A new run, or a new cause or code within one, is logged; the same again is not.
    let new_cause = session
        .failing
        .as_ref()
        .is_none_or(|failing| failing.kind != failure.kind || failing.code != failure.code);
    if new_cause {
        notes.push(failure.note(&exchange));
    }
    let since = session
        .failing
        .as_ref()
        .map_or(now, |failing| failing.since);
    session.failing = Some(SyncFailing {
        since,
        kind: failure.kind,
        code: failure.code,
        text: failure.text,
    });
    (overdue(session, now, grace, notes), new_cause)
}

impl Runtime {
    /// Records one account's sync. Failed syncs that last past the owner's grace period pause its
    /// agents and say so, once; an incomplete pause is retried silently on later syncs; agents
    /// are never un-paused automatically. The start of a failure run, a change in its cause, the
    /// pause and the recovery are written to the operation log. A session replaced or removed
    /// while it synced is not the one this result belongs to.
    pub(super) fn after_sync(
        &mut self,
        account_id: &str,
        engine: &Arc<ExchangeEngine>,
        result: Result<(), SyncFailure>,
        pass: u64,
        grace: Grace,
    ) {
        let grace = match grace {
            Grace::Owners => self.grace_period(),
            Grace::None => Duration::ZERO,
        };
        let now = tokio::time::Instant::now();
        let mut lost = None;
        let mut retry_pause = false;
        let mut synced = false;
        let mut notes = Vec::new();
        let mut refused = None;
        if let Some(session) = self.exchanges.get_mut(account_id) {
            if Arc::ptr_eq(&session.engine, engine) {
                synced = result.is_ok();
                let failure = result
                    .as_ref()
                    .err()
                    .map(|failure| (failure.code.clone(), failure.text.clone()));
                let exchange = session.exchange.clone();
                let new_cause;
                (lost, new_cause) = record_sync(session, result, now, grace, &mut notes);
                retry_pause = self.pause_owed.contains(account_id);
                // Told at once, not after the grace period: the owner has to fix the allowlist
                // either way. Once per failing run, or when its cause changes.
                if new_cause {
                    refused = failure.map(|(code, text)| (exchange, code, text));
                }
            }
        }
        self.log_notes(&notes);
        if let Some((exchange, code, text)) = refused {
            let account = self.account_name(account_id);
            self.notify_ip_refusal(&account, &exchange, code.as_deref(), &text);
        }
        if synced {
            self.settle_synced(account_id, pass);
            self.notify_position_changes(account_id, engine);
        }
        if lost.is_some() || retry_pause {
            self.pause_for_lost_sync(account_id, lost);
        }
        self.invalidate(SYNCED);
    }

    /// Tells the owner's channels what changed in the account's positions since the last good
    /// sync. The first sync of a session only records them: they were not opened just now.
    fn notify_position_changes(&mut self, account_id: &str, engine: &Arc<ExchangeEngine>) {
        let current = super::notify::positions_seen(&engine.positions());
        let Some(session) = self.exchanges.get_mut(account_id) else {
            return;
        };
        let Some(before) = session.positions_seen.replace(current.clone()) else {
            return;
        };
        let changes = super::notify::position_changes(&before, &current);
        if changes.is_empty() {
            return;
        }
        let exchange = self.exchange_name_of(account_id);
        let account = self.account_name(account_id);
        for (symbol, change) in &changes {
            self.notify(super::notify::NotifyKind::PositionChanged, |words, at| {
                Message::position(words, &account, &exchange, symbol, change, at)
            });
        }
    }

    fn account_name(&self, account_id: &str) -> String {
        self.engine()
            .store()
            .get_account(account_id)
            .ok()
            .flatten()
            .map_or_else(|| "Account".to_string(), |a| a.name)
    }

    fn grace_period(&self) -> Duration {
        Duration::from_secs(u64::from(sync_grace_seconds(self.connection())))
    }

    fn log_notes(&self, notes: &[String]) {
        if let Some(log) = &self.operation_logs {
            for note in notes {
                log.record(format_args!("{note}"));
            }
        }
    }

    /// Pauses the agents of every account whose failed syncs have outlasted the grace period
    /// while a sync pass is still out, which a slow pass would otherwise hold back.
    pub(super) fn pause_overdue_syncs(&mut self) {
        let grace = self.grace_period();
        let now = tokio::time::Instant::now();
        let mut notes = Vec::new();
        let lost: Vec<(String, String)> = self
            .exchanges
            .iter_mut()
            .filter_map(|(id, session)| {
                overdue(session, now, grace, &mut notes).map(|text| (id.clone(), text))
            })
            .collect();
        self.log_notes(&notes);
        for (account_id, text) in lost {
            self.pause_for_lost_sync(&account_id, Some(text));
        }
        if !notes.is_empty() {
            self.invalidate(SYNCED);
        }
    }

    /// Pauses `account_id`'s agents after a lost sync. `lost` is set when the sync was just
    /// found lost, which says so; otherwise this retries a pause still owed, silently. The pause
    /// is retried while it is still owed (agents may keep trading otherwise).
    fn pause_for_lost_sync(&mut self, account_id: &str, lost: Option<String>) {
        let exchange = self.exchange_name_of(account_id);
        let paused = self.pause_account_agents(account_id, &format!("Lost sync with {exchange}"));
        if let Err(error) = &paused {
            tracing::warn!(error = %error.message(), "could not pause agents after a lost sync");
        }
        // Logged once the pause has landed; a failed first attempt is logged too, but not each
        // silent retry.
        let note = match (&paused, lost.is_some()) {
            (Ok(_), _) => Some("agents paused after a lost exchange sync"),
            (Err(_), true) => Some("could not pause agents after a lost exchange sync; retrying"),
            (Err(_), false) => None,
        };
        if let Some(note) = note {
            self.log_notes(&[note.to_string()]);
        }
        if paused.is_ok() {
            self.pause_owed.remove(account_id);
        } else {
            self.pause_owed.insert(account_id.to_string());
        }
        if let Some(text) = lost {
            let name = self
                .engine()
                .store()
                .get_account(account_id)
                .ok()
                .flatten()
                .map(|a| a.name)
                .unwrap_or_else(|| "undefined".to_string());
            let reason = self.redact(&text);
            let message = format!("{name}: lost sync with {exchange}. Agents paused. {reason}");
            self.notify(super::notify::NotifyKind::SyncLost, |words, at| {
                Message::sync_lost(words, &name, &exchange, &reason, at)
            });
            self.emit(ServerEvent::Toast {
                level: ToastLevel::Error,
                message,
            });
        }
        self.invalidate(SYNCED);
    }

    /// Whether `account_id`'s syncs are failing (inside the grace period or past it).
    pub(super) fn sync_failing(&self, account_id: &str) -> bool {
        self.exchanges
            .get(account_id)
            .is_some_and(|session| session.failing.is_some())
    }

    /// The owner's grace period, in seconds (see [`SYNC_GRACE_SETTING`]).
    pub fn sync_grace(&self) -> u32 {
        sync_grace_seconds(self.connection())
    }

    pub fn set_sync_grace(&mut self, seconds: u32) -> Result<(), ApiError> {
        if seconds > MAX_SYNC_GRACE_SECONDS {
            return Err(ApiError::bad_request(format!(
                "The sync grace period must be 0 to {MAX_SYNC_GRACE_SECONDS} seconds"
            )));
        }
        mochi_store::set_setting(self.connection(), SYNC_GRACE_SETTING, &seconds)
            .map_err(|error| self.api_error(error))
    }

    /// Syncs sooner: an exchange's private stream said an account changed. A pass already out
    /// is followed by another once it ends, since it may have read the account before the change.
    pub(super) fn request_sync(&mut self) {
        self.sync_requested = true;
    }

    /// Node's `liveTick`: every 5 s it syncs every exchange account first, then runs the agents.
    /// While a sync pass is out, later ticks are skipped, as Node's `liveTicking` guard does.
    pub(super) fn live_tick(&mut self) {
        // Every tick, even one skipped while a sync is out: a plugin's idle time is wall time.
        self.stop_idle_plugins();
        // Every tick too: a sync pass still out must not hold back a pause that is due.
        self.pause_overdue_syncs();
        self.restore_held_pairs();
        self.start_paper_feeds();
        if self.live_ticking {
            return;
        }
        let now = tokio::time::Instant::now();
        let gap = if self.sync_requested {
            EARLY_SYNC_GAP
        } else {
            EXCHANGE_SYNC
        };
        let due = self.last_exchange_sync_at.is_none_or(|at| now - at >= gap);
        if due {
            self.last_exchange_sync_at = Some(now);
            self.sync_requested = false;
            let sessions = self.prepare_exchange_sync();
            if let (false, Some(runtime)) = (sessions.1.is_empty(), self.handle.clone()) {
                self.live_ticking = true;
                self.tasks.push(Box::pin(async move {
                    let pass = std::panic::AssertUnwindSafe(sync_all(runtime, sessions));
                    let _ = pass.catch_unwind().await;
                    Box::new(|r: &mut Runtime| {
                        r.live_ticking = false;
                        r.after_live_sync();
                    }) as Command
                }));
                return;
            }
        }
        self.after_live_sync();
    }
}

#[cfg(test)]
mod tests {
    use mochi_exchange::engine::EngineError;
    use mochi_exchange::venue::VenueError;

    use super::{Saved, SyncFailure};

    fn refused(code: &str) -> EngineError {
        EngineError::Venue(VenueError::Rejection {
            code: code.into(),
            message: "IP whitelist does not include 203.0.113.7".into(),
            display: format!("OKX {code}: IP whitelist does not include 203.0.113.7"),
            kind: None,
        })
    }

    /// A refused sync's log line names the exchange's code, and never its message.
    #[test]
    fn a_refused_sync_logs_its_code_and_not_its_message() {
        let failure = SyncFailure::new(&refused("50110"));
        assert_eq!(failure.kind, "refused by the exchange");
        assert_eq!(failure.code.as_deref(), Some("50110"));
        let note = failure.note("okx");
        assert_eq!(
            note,
            "exchange sync failed (okx): refused by the exchange, code 50110"
        );
        assert!(!note.contains("203.0.113.7"));
    }

    /// A code that does not look like one stays out of the log; failures that are not refusals
    /// carry none.
    #[test]
    fn only_code_shaped_codes_are_logged() {
        for code in [
            "",
            "50110 IP 203.0.113.7",
            "x".repeat(17).as_str(),
            "50110\nfake",
        ] {
            let failure = SyncFailure::new(&refused(code));
            assert_eq!(failure.code, None, "{code:?}");
            assert_eq!(
                failure.note("okx"),
                "exchange sync failed (okx): refused by the exchange"
            );
        }
        assert_eq!(
            SyncFailure::new(&refused("-1021")).code.as_deref(),
            Some("-1021")
        );
        let timeout = SyncFailure::new(&EngineError::Venue(VenueError::Unknown("x".into())));
        assert_eq!(timeout.code, None);
    }

    /// A saved key that lacks a field the plugin asks for is refused, naming the field only.
    #[test]
    fn a_saved_key_missing_a_field_is_refused() {
        let manifest = mochi_exchange_okx::manifest();
        let mut saved: Saved = serde_json::from_str(
            r#"{"apiKey":"key-1","secretKey":"secret-1","environment":"OKX_LIVE"}"#,
        )
        .unwrap();
        let error = saved.credentials(&manifest).unwrap_err();
        assert_eq!(
            error.message(),
            "The saved key is missing its Passphrase. Connect it again by hand."
        );

        let mut saved: Saved = serde_json::from_str(
            r#"{"apiKey":"key-1","secretKey":"secret-1","passphrase":"pass-1","environment":"OKX_LIVE"}"#,
        )
        .unwrap();
        let fields = saved.credentials(&manifest).unwrap();
        let names: Vec<_> = fields.keys().map(String::as_str).collect();
        assert_eq!(names, ["api_key", "passphrase", "secret_key"]);
        assert_eq!(fields["secret_key"].as_str(), "secret-1");
    }
}
