//! Binance's user-data stream, only as a signal that the account changed (see
//! `mochi_plugin_sdk::private`). A listen key from REST names the account in the URL, so there is
//! no login frame; the key is extended every 30 minutes. Whatever the stream pushes is never read
//! as account state.
//!
//! Binance retired the old `/ws/<key>` paths on 2026-04-23; user data now has its own `/private`
//! route. UNCONFIRMED against Binance: the Demo stream host and route
//! (`fstream.binancefuture.com/private/ws/`), which Binance does not document, and that the Demo
//! REST host issues listen keys for it. A wrong guess only leaves the account on its regular
//! sync.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mochi_plugin_sdk::private::{BoxFuture, PrivateStream};
use serde_json::Value;

use crate::{BinanceClient, BinanceEnv};

pub const STREAM_LIVE: &str = "wss://fstream.binance.com/private/ws/";
pub const STREAM_DEMO: &str = "wss://fstream.binancefuture.com/private/ws/";
/// A listen key lapses after 60 minutes without a keep-alive.
const KEEP_EVERY: Duration = Duration::from_secs(30 * 60);
/// The events that report the account changed.
const UPDATES: [&str; 3] = ["ACCOUNT_UPDATE", "ORDER_TRADE_UPDATE", "TRADE_LITE"];

pub struct BinancePrivate {
    client: Arc<BinanceClient>,
    base: &'static str,
    /// The key the open socket was dialled with.
    key: Mutex<Option<String>>,
}

impl BinancePrivate {
    /// `client` is a client of the session's own key, used only for the listen key.
    pub fn new(client: Arc<BinanceClient>) -> Self {
        let base = match client.env() {
            BinanceEnv::Live => STREAM_LIVE,
            BinanceEnv::Demo => STREAM_DEMO,
        };
        BinancePrivate {
            client,
            base,
            key: Mutex::new(None),
        }
    }
}

impl PrivateStream for BinancePrivate {
    fn url(&self) -> BoxFuture<'_, Result<String, &'static str>> {
        Box::pin(async move {
            let key = self
                .client
                .listen_key()
                .await
                .map_err(|_| "could not get a listen key")?;
            let url = format!("{}{key}", self.base);
            *self.key.lock().unwrap_or_else(|e| e.into_inner()) = Some(key);
            Ok(url)
        })
    }

    fn is_update(&self, raw: &str) -> bool {
        is_update(raw)
    }

    /// After `listenKeyExpired` the socket carries nothing more; a redial asks for a fresh key.
    fn is_closed(&self, raw: &str) -> bool {
        event(raw).as_deref() == Some("listenKeyExpired")
    }

    fn keep_alive_every(&self) -> Option<Duration> {
        Some(KEEP_EVERY)
    }

    fn keep_alive(&self) -> BoxFuture<'_, Result<(), &'static str>> {
        Box::pin(async move {
            let kept = self
                .client
                .keep_listen_key()
                .await
                .map_err(|_| "could not extend the listen key")?;
            // A different key means the socket's own lapsed: it hears nothing more, so redial.
            let same = self
                .key
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref()
                == Some(kept.as_str());
            if same {
                Ok(())
            } else {
                Err("the listen key changed")
            }
        })
    }
}

fn event(raw: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(raw).ok()?;
    value.get("e").and_then(Value::as_str).map(str::to_string)
}

fn is_update(raw: &str) -> bool {
    event(raw).is_some_and(|event| UPDATES.contains(&event.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_and_order_events_are_updates() {
        assert!(is_update(r#"{"e":"ACCOUNT_UPDATE","E":1,"a":{}}"#));
        assert!(is_update(r#"{"e":"ORDER_TRADE_UPDATE","E":1,"o":{}}"#));
        assert!(!is_update(r#"{"e":"listenKeyExpired","E":1}"#));
        assert!(!is_update(r#"{"e":"MARGIN_CALL"}"#) && !is_update("not json"));
        assert_eq!(
            event(r#"{"e":"listenKeyExpired","E":1}"#).as_deref(),
            Some("listenKeyExpired")
        );
        assert_eq!(STREAM_LIVE, "wss://fstream.binance.com/private/ws/");
    }
}
