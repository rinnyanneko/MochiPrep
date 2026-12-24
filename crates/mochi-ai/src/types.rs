use indexmap::IndexMap;
use mochi_domain::{
    AccountBalance, AssetKind, Candle, NewsItem, PositionSide, PositionView, Quote, RiskSettings,
    Timeframe,
};
use serde::{Deserialize, Serialize};
use std::{future::Future, pin::Pin};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProviderKind {
    /// Only read back from databases made before the mock AI was removed; never runs.
    Mock,
    OpenaiCompatible,
    Openai,
    Anthropic,
    Gemini,
    Deepseek,
    Opencode,
    Openrouter,
}

// Header values can contain credentials, so this type intentionally has no Debug implementation.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: Option<String>,
    pub default_model: String,
    #[serde(rename = "inputPricePerMTok")]
    pub input_price_per_m_tok: Option<f64>,
    #[serde(rename = "outputPricePerMTok")]
    pub output_price_per_m_tok: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_headers: Option<IndexMap<String, String>>,
    pub created_at: i64,
}

pub type IndicatorSnapshot = IndexMap<String, Option<f64>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketContext {
    pub symbol: String,
    pub timeframe: Timeframe,
    pub now: i64,
    pub horizon_sec: f64,
    pub candles: Vec<Candle>,
    pub indicators: IndicatorSnapshot,
    pub quote: Quote,
    pub position: Option<PositionView>,
    pub balance: AccountBalance,
    pub risk: RiskSettings,
    pub strategy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub news: Option<Vec<NewsItem>>,
    /// The pair's position has a fill whose exchange-held stop could not be placed (an exchange
    /// that places the stop after the fill), so the model can close or protect it. Never set on
    /// OKX, Bybit or paper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unprotected_fill: Option<UnprotectedFillNote>,
    /// The agent's own closed trades in the pair and what a trade costs. Only set for an agent
    /// whose owner turned it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub past_trades: Option<PastTrades>,
    /// What the pair's price follows, from its exchange. Left out for crypto, whose prompt is
    /// as it was before stock and commodity pairs.
    #[serde(default, skip_serializing_if = "AssetKind::is_crypto")]
    pub asset_kind: AssetKind,
}

/// What an agent is shown of its own past in one pair. Computed from stored results: numbers and
/// fixed words only, never text a model or an exchange wrote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PastTrades {
    pub costs: TradingCosts,
    /// How many closed positions the rest is about, at most the newest 30. 0 when the agent has
    /// none it can claim.
    pub closed_trades: usize,
    /// All of them, then the longs and the shorts. `None` while there are too few to judge by.
    pub summary: Option<TradeSummary>,
    pub long: Option<TradeSummary>,
    pub short: Option<TradeSummary>,
    /// The newest few, newest first.
    pub recent: Vec<RecentTrade>,
}

/// Percentages of the price, from the rates the risk engine sizes with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradingCosts {
    pub taker_fee_pct: f64,
    pub round_trip_fee_pct: f64,
    /// The round-trip fee plus the expected slippage.
    pub round_trip_cost_pct: f64,
}

/// Results in USDT, after fees and funding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeSummary {
    pub trades: usize,
    pub win_rate_pct: f64,
    pub net_pnl: String,
    pub average_win: Option<String>,
    pub average_loss: Option<String>,
    pub median_minutes_held: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentTrade {
    /// `LONG` or `SHORT`.
    pub side: String,
    pub minutes_held: f64,
    pub net_pnl: String,
}

/// What the model is told about an unprotected fill: only its side and why, already redacted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnprotectedFillNote {
    pub side: PositionSide,
    pub reason: String,
}

#[derive(Clone)]
pub struct AiRequest {
    pub model: String,
    pub system: String,
    pub user: String,
    /// Connection tests send prompts without a trading snapshot. Mock analysis requires one.
    pub context: Option<MarketContext>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiResponse {
    pub text: String,
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProviderErrorCode {
    NoKey,
    Auth,
    RateLimit,
    Timeout,
    Network,
    Server,
    Http,
    BadResponse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub code: ProviderErrorCode,
    pub message: String,
}
impl ProviderError {
    pub fn new(code: ProviderErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn critical(&self) -> bool {
        matches!(
            self.code,
            ProviderErrorCode::NoKey | ProviderErrorCode::Auth
        )
    }
}
impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ProviderError {}

pub type CompletionFuture<'a> =
    Pin<Box<dyn Future<Output = Result<AiResponse, ProviderError>> + Send + 'a>>;
/// Dropping the future cancels its HTTP request. Callers may select it against lifecycle signals.
pub trait AiProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;
    fn complete<'a>(&'a self, request: &'a AiRequest) -> CompletionFuture<'a>;
}
