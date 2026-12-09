//! OKX's private WebSocket, only as a signal that the account changed (see
//! `mochi_plugin_sdk::private`). It logs in with the session's key and subscribes to the account's
//! swap orders, swap positions and balance; whatever it pushes is never read as account state.
//!
//! UNCONFIRMED against OKX: the demo host (`wspap.okx.com:8443`) and that a demo login needs no
//! other marker than that host. A wrong guess only leaves the account on its regular sync.

use std::time::{SystemTime, UNIX_EPOCH};

use mochi_plugin_sdk::private::{BoxFuture, Login, PrivateStream};
use serde_json::{json, Value};

use crate::{sign, Credentials, Venue};

pub const PRIVATE_LIVE: &str = "wss://ws.okx.com:8443/ws/v5/private";
pub const PRIVATE_DEMO: &str = "wss://wspap.okx.com:8443/ws/v5/private";
/// What OKX signs a WebSocket login over, after the timestamp: `GET` and this path.
const LOGIN_PATH: &str = "/users/self/verify";

pub struct OkxPrivate {
    credentials: Credentials,
    url: &'static str,
    /// Unix seconds; tests fix it.
    clock: fn() -> i64,
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl OkxPrivate {
    pub fn new(credentials: Credentials, venue: Venue) -> Self {
        let url = match venue {
            Venue::OkxLive => PRIVATE_LIVE,
            Venue::OkxDemo => PRIVATE_DEMO,
        };
        OkxPrivate {
            credentials,
            url,
            clock: unix_seconds,
        }
    }
}

impl PrivateStream for OkxPrivate {
    fn url(&self) -> BoxFuture<'_, Result<String, &'static str>> {
        let url = self.url.to_string();
        Box::pin(async move { Ok(url) })
    }

    fn login(&self) -> Option<String> {
        let timestamp = (self.clock)().to_string();
        let signature = sign(
            self.credentials.secret_key(),
            &timestamp,
            "GET",
            LOGIN_PATH,
            "",
        );
        Some(
            json!({
                "op": "login",
                "args": [{
                    "apiKey": self.credentials.api_key(),
                    "passphrase": self.credentials.passphrase(),
                    "timestamp": timestamp,
                    "sign": signature,
                }],
            })
            .to_string(),
        )
    }

    fn login_reply(&self, raw: &str) -> Login {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            return Login::Other;
        };
        match value.get("event").and_then(Value::as_str) {
            Some("login") if value.get("code").and_then(Value::as_str) == Some("0") => {
                Login::Accepted
            }
            Some("login" | "error") => Login::Refused,
            _ => Login::Other,
        }
    }

    fn subscribe(&self) -> Vec<String> {
        vec![json!({
            "op": "subscribe",
            "args": [
                { "channel": "orders", "instType": "SWAP" },
                { "channel": "positions", "instType": "SWAP" },
                { "channel": "account" },
            ],
        })
        .to_string()]
    }

    /// A push carries `arg` and `data`; acknowledgements carry `event`, and pongs are `pong`.
    fn is_update(&self, raw: &str) -> bool {
        serde_json::from_str::<Value>(raw)
            .is_ok_and(|v| v.get("arg").is_some() && v.get("data").is_some())
    }

    fn ping(&self) -> Option<&'static str> {
        Some("ping")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(venue: Venue) -> OkxPrivate {
        OkxPrivate {
            credentials: Credentials::new("key-1", "secret-1", "pass-1"),
            url: match venue {
                Venue::OkxLive => PRIVATE_LIVE,
                Venue::OkxDemo => PRIVATE_DEMO,
            },
            clock: || 1_700_000_000,
        }
    }

    #[test]
    fn logs_in_with_a_signature_over_the_verify_path() {
        let login: Value = serde_json::from_str(&stream(Venue::OkxLive).login().unwrap()).unwrap();
        let args = &login["args"][0];
        assert_eq!(login["op"], "login");
        assert_eq!(args["apiKey"], "key-1");
        assert_eq!(args["passphrase"], "pass-1");
        assert_eq!(args["timestamp"], "1700000000");
        assert_eq!(
            args["sign"],
            sign("secret-1", "1700000000", "GET", "/users/self/verify", "")
        );
    }

    #[test]
    fn reads_login_answers_and_pushes() {
        let s = stream(Venue::OkxDemo);
        assert_eq!(
            s.login_reply(r#"{"event":"login","code":"0","msg":""}"#),
            Login::Accepted
        );
        assert_eq!(
            s.login_reply(r#"{"event":"error","code":"60009","msg":"x"}"#),
            Login::Refused
        );
        assert_eq!(s.login_reply("pong"), Login::Other);
        assert!(s.is_update(r#"{"arg":{"channel":"orders"},"data":[{}]}"#));
        assert!(!s.is_update(r#"{"event":"subscribe","arg":{"channel":"orders"}}"#));
        assert!(!s.is_update("pong"));
        assert_eq!(stream(Venue::OkxDemo).url, PRIVATE_DEMO);
    }
}
