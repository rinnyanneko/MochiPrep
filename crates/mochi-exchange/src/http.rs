//! The signed-request HTTP transport every exchange client shares: the one place that fixes the
//! TLS roots, the proxy and redirect policy, and the per-request deadline. A credential-bearing
//! header must never reach another host or a log, so none of those settings is copied per
//! exchange.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use zeroize::Zeroize;

use crate::venue::BoxFuture;

pub const TIMEOUT_MS: u64 = 8_000;
/// What fetch's `AbortSignal.timeout` rejects with.
pub const TIMEOUT_TEXT: &str = "The operation was aborted due to timeout";

/// Header names whose values are credentials or signatures: marked sensitive so no HTTP debug
/// output can show them.
const SENSITIVE: &[&str] = &[
    "ok-access-key",
    "ok-access-sign",
    "ok-access-passphrase",
    "x-bapi-api-key",
    "x-bapi-sign",
    "x-mbx-apikey",
];

/// Binance signs in the request itself, not a header: the `signature` parameter of the query (a
/// `GET` or `DELETE`) or of the form body (a `POST`). `Debug` shows it as this instead.
const REDACTED: &str = "<redacted>";

/// `text` with the value of every `signature=` parameter replaced, so no debug output shows a
/// signature. Text without one (every OKX and Bybit request) comes back unchanged.
fn redact_signature(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, part) in text.split('&').enumerate() {
        if index > 0 {
            out.push('&');
        }
        // The first part of a URL is `path?name=value`: the parameter starts after the `?`.
        let (head, param) = match part.rsplit_once('?') {
            Some((head, param)) => (Some(head), param),
            None => (None, part),
        };
        if let Some(head) = head {
            out.push_str(head);
            out.push('?');
        }
        match param.strip_prefix("signature=") {
            Some(_) => {
                out.push_str("signature=");
                out.push_str(REDACTED);
            }
            None => out.push_str(param),
        }
    }
    out
}

/// A signed request. The key, passphrase and signature headers are wiped on drop and never shown
/// by `Debug`, nor is a `signature` parameter in the URL or body.
pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    /// Absent for an empty body, as Node sends none.
    pub body: Option<String>,
}

impl HttpRequest {
    /// A header by name, ignoring case as `Headers.get` does.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| *name).collect();
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &redact_signature(&self.url))
            .field("headers", &names)
            .field("body", &self.body.as_deref().map(redact_signature))
            .finish()
    }
}

impl Drop for HttpRequest {
    fn drop(&mut self) {
        for (_, value) in &mut self.headers {
            value.zeroize();
        }
    }
}

pub struct HttpReply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// How an exchange client reaches its exchange. An error is the text a failed `fetch` gives in
/// Node.
pub trait Transport: Send + Sync {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpReply, String>>;
}

/// The real network: rustls over the Mozilla root store, no proxy, 8 s per request.
pub struct NetTransport {
    client: reqwest::Client,
    timeout: Duration,
}

impl NetTransport {
    pub fn new() -> Self {
        Self::with_timeout(Duration::from_millis(TIMEOUT_MS))
    }

    /// Tests shorten the deadline so a stalled loopback server fails fast.
    pub fn with_timeout(timeout: Duration) -> Self {
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config())
            // Node's fetch ignores proxy variables; so does this.
            .no_proxy()
            // No exchange API this transport serves redirects, and a redirect must not carry the
            // signed headers (OK-ACCESS-*, X-BAPI-*) to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("an HTTP client with a preconfigured TLS config always builds");
        NetTransport { client, timeout }
    }
}

impl NetTransport {
    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

impl Default for NetTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for NetTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpReply, String>> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .expect("the clients only send GET, POST and DELETE");
        let mut builder = self.client.request(method, request.url.as_str());
        for (name, value) in &request.headers {
            // An unusable value fails the send as an unreachable host does.
            let Ok(mut value) = reqwest::header::HeaderValue::from_str(value) else {
                return Box::pin(async { Err("fetch failed".to_string()) });
            };
            value.set_sensitive(SENSITIVE.contains(&name.to_ascii_lowercase().as_str()));
            builder = builder.header(*name, value);
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        drop(request);
        let timeout = self.timeout;
        Box::pin(async move {
            let deadline = tokio::time::Instant::now() + timeout;
            // Node's undici says only "fetch failed", and so does this: the cause can carry the
            // URL or a header, and the text must never carry a credential.
            let response = match tokio::time::timeout_at(deadline, builder.send()).await {
                Err(_) => return Err(TIMEOUT_TEXT.to_string()),
                Ok(Err(_)) => return Err("fetch failed".to_string()),
                Ok(Ok(response)) => response,
            };
            let status = response.status().as_u16();
            // Node reads the body under the same 8 s signal. A body that fails or times out makes
            // `response.json()` throw, which the client reports as an answer without JSON; an
            // empty body reads the same way here.
            let body = match tokio::time::timeout_at(deadline, response.bytes()).await {
                Ok(Ok(bytes)) => bytes.to_vec(),
                _ => Vec::new(),
            };
            Ok(HttpReply { status, body })
        })
    }
}

/// rustls with the ring provider and the Mozilla roots.
pub fn tls_config() -> rustls::ClientConfig {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(url: &str, body: Option<&str>) -> HttpRequest {
        HttpRequest {
            method: "GET",
            url: url.to_string(),
            headers: vec![("X-MBX-APIKEY", "key-value".to_string())],
            body: body.map(str::to_string),
        }
    }

    #[test]
    fn debug_hides_a_signature_parameter() {
        let shown = format!(
            "{:?}",
            request(
                "https://fapi.binance.com/fapi/v1/order?symbol=BTCUSDT&timestamp=1&signature=abc123",
                Some("symbol=BTCUSDT&signature=def456"),
            )
        );
        assert!(
            !shown.contains("abc123") && !shown.contains("def456"),
            "{shown}"
        );
        assert!(!shown.contains("key-value"), "{shown}");
        assert!(shown.contains("symbol=BTCUSDT&timestamp=1&signature=<redacted>"));
        // A signature as the only parameter, right after the `?`.
        let shown = format!("{:?}", request("https://h/p?signature=abc123", None));
        assert!(
            shown.contains("https://h/p?signature=<redacted>"),
            "{shown}"
        );
    }

    #[test]
    fn debug_leaves_other_requests_unchanged() {
        let url = "https://www.okx.com/api/v5/trade/order?instId=BTC-USDT-SWAP&ordId=1";
        let body = r#"{"category":"linear","symbol":"BTCUSDT","qty":"0.01"}"#;
        assert_eq!(redact_signature(url), url);
        assert_eq!(redact_signature(body), body);
    }

    #[test]
    fn the_binance_key_header_is_sensitive() {
        assert!(SENSITIVE.contains(&"x-mbx-apikey"));
    }
}
