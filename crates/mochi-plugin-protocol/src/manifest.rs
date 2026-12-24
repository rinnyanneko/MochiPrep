//! What a plugin declares about itself in its `hello` answer, and what its package signs.

use mochi_domain::Environment;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Manifest {
    /// Lowercase, e.g. `okx`.
    pub id: String,
    pub name: String,
    pub version: String,
    pub protocol_version: u32,
    #[schemars(with = "Vec<String>")]
    pub environments: Vec<Environment>,
    pub credential_fields: Vec<CredentialField>,
    pub capabilities: Capabilities,
    /// The hosts the plugin talks to, shown to the owner before they trust it.
    pub domains: Vec<String>,
    pub instrument_ids: InstrumentIdRule,
    pub pages: Pages,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed: Option<FeedInfo>,
    /// The exchange's refusal codes that mean the caller's IP is not on the key's allowlist, so
    /// the core can tell the owner to update it. Absent is none, and none is left out when
    /// written, so manifests and cores from before it read each other unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ip_refusal_codes: Vec<String>,
    /// Filled in by the package; the plugin's own `hello` answer leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CredentialField {
    pub name: String,
    pub label: String,
    /// Never shown again once typed.
    pub secret: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Capabilities {
    pub native_protection: NativeProtection,
    /// The plugin can report whether the key may withdraw or trade.
    pub key_permissions: bool,
    pub demo: bool,
    /// How far back a lookup by client order id can see, when the exchange limits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_order_lookup_window_secs: Option<u64>,
    /// Attached stop-loss and take-profit legs carry client ids the core chose. False when the
    /// exchange names them itself; the core then matches them by (parent client id, leg).
    /// Manifests written before this field exist decode as true, and true is left out when
    /// written, so an exchange that keeps our ids (OKX) says exactly what it said before.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    #[schemars(extend("default" = true))]
    pub attached_algo_ids: bool,
    /// The exchange attaches stop-loss and take-profit legs to the entry order itself. False
    /// when it has no such bracket (Binance): the core then places the protective orders after
    /// the entry fills and treats an entry without them as unprotected until they exist.
    /// Absent decodes as true and true is left out when written, like `attached_algo_ids`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    #[schemars(extend("default" = true))]
    pub attached_protection: bool,
    /// The owner's one exception to never resending (AGENTS.md) applies: a fill's stop the core
    /// sent, which two lookups by its client id at least 65 s apart find does not exist, may be
    /// placed once more under a new id. Declare it only where the exchange refuses a signed
    /// request older than a receive window of at most 5 s, and a lookup by client id answers
    /// "no such order" only when there is none: then the first request can no longer come into
    /// force beside the second. The core honours it only with `attached_protection` false; only
    /// Binance declares it. Absent is false, and false is left out when written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaces_lost_stops: bool,
    /// The plugin watches each session's private stream and sends `account_update` events.
    /// Absent is false, and false is left out when written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account_stream: bool,
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// Which protective orders the exchange holds itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NativeProtection {
    pub stop_loss: bool,
    pub take_profit: bool,
    pub trailing: bool,
    /// The exchange's trailing stop can take its callback as a price distance (a spread), not
    /// only as a ratio. False when it cannot (Binance's callbackRate is a percentage only).
    /// Absent decodes as true; true is left out.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    #[schemars(extend("default" = true))]
    pub trailing_spread: bool,
    /// The exchange holds several trailing stops on one position at once, each an order of its own
    /// with its own size and activation price, and all of them only ever close it. Absent is
    /// false, and false is left out when written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trailing_stages: bool,
}

/// The most rows each paged call returns; a shorter page is the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Pages {
    pub recent_fills: usize,
    pub execution_history: usize,
    pub positions_history: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeedInfo {
    pub provider: String,
    /// Minutes of history one `history_bars` page holds.
    pub history_page: usize,
    /// The feed's instrument specs may lack fields (maximum leverage, maintenance margin rate)
    /// that only a signed per-account read supplies. The core then holds such a pair as pending,
    /// not tradable, until a bracket read completes it. Absent is false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub instruments_partial: bool,
    /// The feed answers `market_summary`: prices, 24-hour turnover and listing time of every
    /// tradable contract at once. Absent is false, and the core then never asks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub market_summary: bool,
}

/// How the exchange's own instrument id follows from a symbol. The engine asks synchronously, so
/// the rule is data: OKX is `{ quote_suffix: "USDT", template: "{base}-USDT-SWAP",
/// keep_if_contains: "-" }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstrumentIdRule {
    /// Dropped once from the end of a symbol to leave the base.
    pub quote_suffix: String,
    /// The id, with `{base}` replaced.
    pub template: String,
    /// A symbol containing this is already an exchange id and stays as it is.
    pub keep_if_contains: String,
}

impl InstrumentIdRule {
    /// The empty symbol stays empty.
    pub fn apply(&self, symbol: &str) -> String {
        if symbol.is_empty()
            || (!self.keep_if_contains.is_empty() && symbol.contains(&self.keep_if_contains))
        {
            return symbol.to_string();
        }
        let base = symbol
            .strip_suffix(self.quote_suffix.as_str())
            .unwrap_or(symbol);
        self.template.replace("{base}", base)
    }
}
