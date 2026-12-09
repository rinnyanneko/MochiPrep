//! Bybit's private WebSocket, only as a signal that the account changed (see
//! `mochi_plugin_sdk::private`). It authenticates with the session's key and subscribes to the
//! account's orders, executions, positions and wallet; whatever it pushes is never read as
//! account state.
//!
//! UNCONFIRMED against Bybit: the demo host (`stream-demo.bybit.com`). A wrong guess only leaves
//! the account on its regular sync.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use mochi_plugin_sdk::private::{BoxFuture, Login, PrivateStream};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::{BybitClient, BybitEnv};

pub const PRIVATE_LIVE: &str = "wss://stream.bybit.com/v5/private";
pub const PRIVATE_DEMO: &str = "wss://stream-demo.bybit.com/v5/private";
/// How far ahead the auth frame's expiry is set: past a small clock difference, short enough
/// that a captured frame is soon useless.
const EXPIRES_IN_MS: i64 = 10_000;

pub struct BybitPrivate {
    /// The stream's own client of the session's key: its key and its measure of Bybit's clock.
    client: Arc<BybitClient>,
    url: &'static str,
    /// Local unix ms; tests fix it.
    clock: fn() -> i64,
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl BybitPrivate {
    /// `client` reads Bybit's clock before every dial, so the auth expiry is in Bybit's time
    /// even on a machine whose clock is off.
    pub fn new(client: Arc<BybitClient>) -> Self {
        let url = match client.env() {
            BybitEnv::Live => PRIVATE_LIVE,
            BybitEnv::Demo => PRIVATE_DEMO,
        };
        BybitPrivate {
            client,
            url,
            clock: unix_ms,
        }
    }
}

/// Lowercase hex HMAC-SHA256(secret, "GET/realtime" + expires), Bybit's WebSocket auth.
fn auth_signature(secret_key: &str, expires: i64) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret_key.as_bytes())
        .expect("HMAC takes a key of any length");
    mac.update(format!("GET/realtime{expires}").as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl PrivateStream for BybitPrivate {
    fn url(&self) -> BoxFuture<'_, Result<String, &'static str>> {
        Box::pin(async move {
            // A failed read keeps the last offset; a wrong one shows as a refused auth.
            let _ = self.client.sync_time().await;
            Ok(self.url.to_string())
        })
    }

    fn login(&self) -> Option<String> {
        let expires = (self.clock)() + self.client.time_offset_ms() + EXPIRES_IN_MS;
        let credentials = self.client.credentials();
        let signature = auth_signature(credentials.secret_key(), expires);
        Some(
            json!({ "op": "auth", "args": [credentials.api_key(), expires, signature] })
                .to_string(),
        )
    }

    fn login_reply(&self, raw: &str) -> Login {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            return Login::Other;
        };
        if value.get("op").and_then(Value::as_str) != Some("auth") {
            return Login::Other;
        }
        match value.get("success").and_then(Value::as_bool) {
            Some(true) => Login::Accepted,
            _ => Login::Refused,
        }
    }

    fn subscribe(&self) -> Vec<String> {
        vec![
            json!({ "op": "subscribe", "args": ["order", "execution", "position", "wallet"] })
                .to_string(),
        ]
    }

    /// A push carries `topic` and `data`; answers carry `op`.
    fn is_update(&self, raw: &str) -> bool {
        serde_json::from_str::<Value>(raw)
            .is_ok_and(|v| v.get("topic").is_some() && v.get("data").is_some())
    }

    fn ping(&self) -> Option<&'static str> {
        Some(r#"{"op":"ping"}"#)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Credentials;

    fn client(env: BybitEnv) -> Arc<BybitClient> {
        Arc::new(BybitClient::new(
            env,
            Credentials::new("key-1", "secret-1"),
            None,
        ))
    }

    fn stream() -> BybitPrivate {
        BybitPrivate {
            client: client(BybitEnv::Live),
            url: PRIVATE_LIVE,
            clock: || 1_700_000_000_000,
        }
    }

    #[test]
    fn authenticates_with_a_signed_expiry() {
        let login: Value = serde_json::from_str(&stream().login().unwrap()).unwrap();
        assert_eq!(login["op"], "auth");
        assert_eq!(login["args"][0], "key-1");
        assert_eq!(login["args"][1], 1_700_000_010_000_i64);
        assert_eq!(
            login["args"][2],
            auth_signature("secret-1", 1_700_000_010_000)
        );
        assert_eq!(auth_signature("secret-1", 1).len(), 64);
    }

    /// The expiry is in Bybit's time: the offset the client measured, read at each login.
    #[test]
    fn the_expiry_follows_the_measured_offset() {
        let s = stream();
        s.client.set_time_offset_ms(-30_000);
        let login: Value = serde_json::from_str(&s.login().unwrap()).unwrap();
        assert_eq!(login["args"][1], 1_699_999_980_000_i64);
    }

    #[test]
    fn reads_auth_answers_and_pushes() {
        let s = stream();
        assert_eq!(
            s.login_reply(r#"{"success":true,"op":"auth","conn_id":"x"}"#),
            Login::Accepted
        );
        assert_eq!(
            s.login_reply(r#"{"success":false,"ret_msg":"Invalid","op":"auth"}"#),
            Login::Refused
        );
        assert_eq!(s.login_reply(r#"{"op":"pong"}"#), Login::Other);
        assert!(s.is_update(r#"{"topic":"order","data":[{}]}"#));
        assert!(!s.is_update(r#"{"success":true,"op":"subscribe"}"#));
        assert_eq!(BybitPrivate::new(client(BybitEnv::Demo)).url, PRIVATE_DEMO);
    }
}
