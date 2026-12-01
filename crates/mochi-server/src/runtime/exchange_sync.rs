//! Keeping exchange accounts in step with OKX: the sync every 5 s inside the live tick, which
//! pauses agents when sync is lost, and unlock's reconnect of saved keys.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use mochi_core::paper::PaperStore;
use mochi_domain::{default_live_limits, AccountVenue, ExchangeId, ServerEvent, ToastLevel, Topic};
use mochi_exchange::engine::ExchangeEngine;
use mochi_plugin_protocol::manifest::Manifest;
use mochi_vault::{exchange_context, open, DataKey};
use serde::Deserialize;
use zeroize::{Zeroize, Zeroizing};

use super::exchange::{saved_name, ExchangeConnect};
use super::execution::{exchange_of, WeakRuntimeHandle};
use super::plugins::display_name;
use super::{Command, Runtime, RuntimeHandle};
use crate::error::ApiError;

/// Node's `EXCHANGE_SYNC_MS`.
pub(super) const EXCHANGE_SYNC: Duration = Duration::from_secs(5);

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
        let result = engine.sync().await.map_err(|error| error.to_string());
        if result.is_ok() {
            engine.spawn_position_history();
        }
        let Some(handle) = runtime.upgrade() else {
            return;
        };
        let _ = handle
            .call(move |r| r.after_sync(&id, &engine, result, pass))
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
                        self.connect_now(input, Some(account_id.clone()), Some(epoch))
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
                let id = account_id.clone();
                let exchange = exchange_of(&account.venue).map_or_else(
                    || display_name(&ExchangeId::okx()),
                    |(e, _)| display_name(&e),
                );
                // Disconnected, connected by hand or forgotten by the owner meanwhile: that is not
                // a failure to report.
                let reported = self
                    .call(move |r| {
                        if r.session_changed_since(&id, epoch) || r.exchange_session(&id).is_some()
                        {
                            return false;
                        }
                        let message = format!(
                            "{name}: could not reconnect to {exchange}. {}",
                            r.redact(&text)
                        );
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

impl Runtime {
    /// Records one account's sync. The change from healthy to unhealthy pauses its agents and says
    /// so, and an incomplete pause is retried silently on later syncs; agents are never un-paused automatically. A session replaced or removed
    /// while it synced is not the one this result belongs to.
    pub(super) fn after_sync(
        &mut self,
        account_id: &str,
        engine: &Arc<ExchangeEngine>,
        result: Result<(), String>,
        pass: u64,
    ) {
        let mut lost = None;
        let mut retry_pause = false;
        let mut synced = false;
        if let Some(session) = self.exchanges.get_mut(account_id) {
            if Arc::ptr_eq(&session.engine, engine) {
                synced = result.is_ok();
                match result {
                    Ok(()) => session.was_healthy = true,
                    Err(text) if session.was_healthy => {
                        session.was_healthy = false;
                        lost = Some(text);
                    }
                    Err(_) => {}
                }
                retry_pause = self.pause_owed.contains(account_id);
            }
        }
        if synced {
            self.settle_synced(account_id, pass);
        }
        if lost.is_none() && !retry_pause {
            self.invalidate(SYNCED);
            return;
        }
        // The pause is retried while it is still owed (agents may keep trading otherwise); only
        // the change to unhealthy says so, so a retry never repeats the toast.
        let exchange = self.exchange_name_of(account_id);
        let paused = self.pause_account_agents(account_id, &format!("Lost sync with {exchange}"));
        if let Err(error) = &paused {
            tracing::warn!(error = %error.message(), "could not pause agents after a lost sync");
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
            let message = format!(
                "{name}: lost sync with {exchange}. Agents paused. {}",
                self.redact(&text)
            );
            self.emit(ServerEvent::Toast {
                level: ToastLevel::Error,
                message,
            });
        }
        self.invalidate(SYNCED);
    }

    /// Node's `liveTick`: every 5 s it syncs every exchange account first, then runs the agents.
    /// While a sync pass is out, later ticks are skipped, as Node's `liveTicking` guard does.
    pub(super) fn live_tick(&mut self) {
        // Every tick, even one skipped while a sync is out: a plugin's idle time is wall time.
        self.stop_idle_plugins();
        if self.live_ticking {
            return;
        }
        let now = tokio::time::Instant::now();
        let due = self
            .last_exchange_sync_at
            .is_none_or(|at| now - at >= EXCHANGE_SYNC);
        if due {
            self.last_exchange_sync_at = Some(now);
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
    use super::Saved;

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
