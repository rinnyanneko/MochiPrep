//! OKX ids and request signing, as `packages/exchanges/src/okx-client.ts` derives them.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::Sha256;

// Client ids are the core's concern and shared by every exchange (mochi-exchange).
pub use mochi_exchange::ids::{to_algo_cl_ord_id, to_cl_ord_id};

/// `BTCUSDT` -> `BTC-USDT-SWAP`. Only one trailing `USDT` is dropped, as Node's `/USDT$/`.
pub fn to_inst_id(symbol: &str) -> String {
    let base = symbol.strip_suffix("USDT").unwrap_or(symbol);
    format!("{base}-USDT-SWAP")
}

/// `BTC-USDT-SWAP` -> `BTCUSDT`, the inverse of [`to_inst_id`]. Anything that is not a USDT swap
/// stays as OKX wrote it, so it never matches a registered pair yet stays distinct.
pub fn from_inst_id(inst_id: &str) -> String {
    match inst_id.strip_suffix("-USDT-SWAP") {
        Some(base) => format!("{base}USDT"),
        None => inst_id.to_string(),
    }
}

/// base64(HMAC-SHA256(secret, timestamp + method + requestPath + body)); `request_path` includes
/// the query string.
pub fn sign(
    secret_key: &str,
    timestamp: &str,
    method: &str,
    request_path: &str,
    body: &str,
) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret_key.as_bytes())
        .expect("HMAC takes a key of any length");
    mac.update(timestamp.as_bytes());
    mac.update(method.as_bytes());
    mac.update(request_path.as_bytes());
    mac.update(body.as_bytes());
    STANDARD.encode(mac.finalize().into_bytes())
}

/// `new Date(ms).toISOString()`, the form OKX wants in `OK-ACCESS-TIMESTAMP`.
pub use mochi_domain::time::iso_string;
