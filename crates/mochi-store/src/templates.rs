//! Agent templates: named sets of agent form settings. Applying one only pre-fills the agent
//! form in the web app, so nothing here can loosen a limit: the agent is still created through
//! the validated agent routes, and every order still passes the risk engine.
//!
//! Built-in presets are defined in code rather than seeded rows, so a release can improve them.
//! They are read-only (the web app offers Duplicate instead of Edit); deleting one only hides it,
//! and [`restore_builtin_agent_templates`] shows every hidden one again.

use mochi_domain::{RiskSettings, StagedExit};
use rusqlite::types::Type;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::{unix_ms, StoreError};

/// Ids of built-in presets start with this, and user templates never do.
pub const BUILTIN_PREFIX: &str = "builtin_";

/// How risky a template's author calls it. It helps the owner choose and limits nothing: the risk
/// settings do that. A built-in's follows from its limits (`tests/agent_templates.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum RiskLevel {
    /// No limit above what a new agent starts with, leverage included.
    Low,
    /// More leverage than that, or up to 1% per trade and 3% a day.
    Medium,
    /// Anything above.
    High,
}

impl RiskLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::Medium => "MEDIUM",
            Self::High => "HIGH",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub built_in: bool,
    pub strategy: String,
    pub timeframe: String,
    pub interval_sec: i64,
    pub execution_mode: String,
    pub risk: RiskSettings,
    pub use_news: bool,
    pub allow_trailing_stop: bool,
    pub learn_from_trades: bool,
    /// None when the owner has not said.
    pub risk_level: Option<RiskLevel>,
    /// None for built-ins, which were never written to the database.
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

/// The fields a user sets; the store adds the id and timestamps.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTemplateFields {
    pub name: String,
    pub description: String,
    pub strategy: String,
    pub timeframe: String,
    pub interval_sec: i64,
    pub execution_mode: String,
    pub risk: RiskSettings,
    pub use_news: bool,
    pub allow_trailing_stop: bool,
    /// Absent in a template file exported before the switch existed.
    #[serde(default)]
    pub learn_from_trades: bool,
    #[serde(default)]
    pub risk_level: Option<RiskLevel>,
}

/// A timeframe and its length in seconds: a preset looks once per candle.
type Candles = (&'static str, i64);
const M5: Candles = ("5m", 300);
const M15: Candles = ("15m", 900);
const H1: Candles = ("1h", 3600);

struct Preset {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    strategy: &'static str,
    candles: Candles,
    allow_trailing_stop: bool,
    learn_from_trades: bool,
    risk_level: RiskLevel,
    risk: RiskSettings,
}

/// Preset risk limits. A stop loss is always required: no preset may leave a position unprotected.
fn limits(
    max_leverage: f64,
    max_risk_per_trade_pct: f64,
    max_daily_loss_pct: f64,
    max_open_positions: f64,
    max_quote_age_sec: f64,
    max_notional: f64,
) -> RiskSettings {
    RiskSettings {
        staged_trailing_exit: None,
        max_leverage,
        max_risk_per_trade_pct,
        max_daily_loss_pct,
        max_open_positions,
        require_stop_loss: true,
        max_quote_age_sec,
        max_notional,
        min_confidence: 0.0,
        trail_instead_of_take_profit: false,
    }
}

/// `risk` with an exit in exactly three stages, as many as the staged presets describe.
fn staged_exit(risk: RiskSettings) -> RiskSettings {
    RiskSettings {
        staged_trailing_exit: Some(StagedExit {
            count: 3,
            exact: true,
        }),
        ..risk
    }
}

/// Every preset suggests rather than trades (SIGNAL) and requires a stop loss, and its risk level
/// says when its limits go beyond what a new agent starts with. Leverage alone only lowers the
/// margin used, since the stop distance sizes the position. Strategy text names only what the prompt
/// carries: candles of the agent's own timeframe and the indicators computed from them (see
/// `mochi-ai`'s indicators). The model is never sent another timeframe to compare against.
///
/// A preset earns its place by how it trades, not by one switch: the owner turns news or another
/// switch on in the form, for any of them.
fn presets() -> [Preset; 8] {
    [
        Preset {
            id: "builtin_conservative",
            name: "Conservative",
            description: "Few, small trades with tight limits. Suggests only.",
            strategy: "Be patient and selective. Only propose a trade when ema20 and ema50 agree \
                       on the trend and price has pulled back to support (for longs) or resistance \
                       (for shorts) in the recent candles. Always set a stop loss beyond the recent \
                       swing and a take profit at least 2x the stop distance. When the picture is \
                       unclear, HOLD.",
            candles: H1,
            allow_trailing_stop: false,
            learn_from_trades: false,
            risk_level: RiskLevel::Low,
            risk: limits(2.0, 0.25, 1.0, 1.0, 30.0, 5_000.0),
        },
        Preset {
            id: "builtin_balanced",
            name: "Balanced",
            description: "Pullback entries in the direction of the trend. Suggests only.",
            strategy: "Trade pullbacks in the direction of the trend, taking ema50 as the trend. \
                       Enter on a confirmation such as a higher low in an uptrend or a lower high \
                       in a downtrend. Set the stop loss beyond the pullback's extreme and the take \
                       profit near the previous swing. Skip trades during sharp, news-driven moves.",
            candles: M15,
            allow_trailing_stop: false,
            learn_from_trades: false,
            risk_level: RiskLevel::Low,
            risk: limits(3.0, 0.5, 2.0, 2.0, 30.0, 20_000.0),
        },
        Preset {
            id: "builtin_trend",
            name: "Trend following",
            description: "5x leverage with 1% risk per trade. 1h breakouts with the trend, held with a trailing stop. Suggests only.",
            strategy: "Follow established trends. Go long only when price and ema20 are above a \
                       rising ema50, and short only when both are below a falling one. Enter on \
                       breakouts of recent ranges, set an initial stop loss on the other side of \
                       the range, and use a trailing stop to stay in the move. Close when the \
                       trend structure breaks.",
            candles: H1,
            allow_trailing_stop: true,
            learn_from_trades: false,
            risk_level: RiskLevel::Medium,
            risk: limits(5.0, 1.0, 3.0, 2.0, 30.0, 20_000.0),
        },
        Preset {
            id: "builtin_high_leverage",
            name: "Trend pullback",
            description: "10x leverage with 0.5% risk per trade. 1h trend pullbacks, few trades. Suggests only.",
            strategy: "Trade pullbacks in the direction of an established trend, and trade rarely. Go long \
                       only when price and ema20 are above a rising ema50, and short only when both are \
                       below a falling one. Enter when price has pulled back toward ema20 and the latest \
                       closed candles show the trend resuming. Set the stop loss beyond the pullback's \
                       extreme and at least 1x atr14 from the entry, never closer just to allow a larger \
                       position. Set the take profit at least 2x the stop distance away, and skip the trade \
                       if recent support or resistance stands in the way. Do not trade when ema20 and ema50 \
                       are flat or crossing repeatedly, or right after a candle much larger than atr14. \
                       Leverage only lowers the margin used: it is never a reason to trade or to take a \
                       weaker setup. Once in a position, leave it to its stop loss and take profit, and \
                       close early only when price closes beyond ema50 against the position. When unclear, \
                       HOLD.",
            candles: H1,
            allow_trailing_stop: false,
            learn_from_trades: true,
            risk_level: RiskLevel::Medium,
            risk: limits(10.0, 0.5, 2.0, 2.0, 30.0, 20_000.0),
        },
        Preset {
            id: "builtin_staged_pullback",
            name: "Staged pullback",
            description: "10x leverage with 0.5% risk per trade. 1h trend pullbacks, few trades, exits in 3 trailing stages. Paper and OKX accounts. Suggests only.",
            strategy: "Trade pullbacks in the direction of an established trend, and trade rarely. Go long \
                       only when price and ema20 are above a rising ema50, and short only when both are below \
                       a falling one. Enter when price has pulled back toward ema20 and the latest closed \
                       candles show the trend resuming. Exit in three trailingStages of kind SPREAD, and \
                       leave stopLoss and takeProfit null. Stage 1 closes 100 and is the way out at a loss: \
                       its callback reaches beyond the pullback's extreme and is at least 1x atr14, never \
                       smaller just to allow a larger position. Stage 2 closes 50, starts at BREAKEVEN and \
                       has a callback of about 0.6x stage 1's. Stage 3 closes 100, starts at a price about 2x \
                       stage 1's callback beyond the entry on the profitable side, and has a callback of \
                       about 0.4x stage 1's. Skip the trade if stage 3's callback is not clearly more than \
                       roundTripCostPct, or if recent support or resistance stands closer than 1.5x stage 1's \
                       callback on the profitable side. Do not trade when ema20 and ema50 are flat or \
                       crossing repeatedly, or right after a candle much larger than atr14. Leverage only \
                       lowers the margin used: it is never a reason to trade or to take a weaker setup. Once \
                       in a position, leave it to its stages. Do not tighten the stop loss just because price \
                       pauses, and close early only when price closes beyond ema50 against the position. When \
                       unclear, HOLD.",
            candles: H1,
            // Stages replace the single trailing stop.
            allow_trailing_stop: false,
            learn_from_trades: true,
            risk_level: RiskLevel::Medium,
            risk: staged_exit(limits(10.0, 0.5, 2.0, 2.0, 30.0, 20_000.0)),
        },
        Preset {
            id: "builtin_fast_staged_pullback",
            name: "Fast staged pullback",
            description: "10x leverage with 1% risk per trade. 15m trend pullbacks with looser entries, exits in 3 trailing stages. Paper and OKX accounts. Suggests only.",
            strategy: "Trade pullbacks in the direction of the trend, taking ema50 as the trend: long while \
                       price holds above it, short while it holds below. Enter when a pullback has ended and \
                       a closed candle moves back in the direction of the trend. Exit in three trailingStages \
                       of kind SPREAD, and leave stopLoss and takeProfit null. Stage 1 closes 100 and is the \
                       way out at a loss: its callback reaches beyond the pullback's extreme and is at least \
                       1.5x atr14, never smaller just to allow a larger position. Stage 2 closes 50, starts \
                       at BREAKEVEN and has a callback of about 0.7x stage 1's. Stage 3 closes 100, starts at \
                       a price about 2x stage 1's callback beyond the entry on the profitable side, and has a \
                       callback of about 0.5x stage 1's. Skip the trade if stage 3's callback is not clearly \
                       more than roundTripCostPct: costs take a larger share of small moves. Do not trade \
                       while price keeps crossing ema50. Leverage only lowers the margin used: it is never a \
                       reason to trade or to take a weaker setup. Once in a position, leave it to its stages. \
                       Do not tighten the stop loss just because price pauses, and close early only when \
                       price closes beyond ema50 against the position. When unclear, HOLD.",
            candles: M15,
            // Stages replace the single trailing stop.
            allow_trailing_stop: false,
            learn_from_trades: true,
            risk_level: RiskLevel::Medium,
            risk: staged_exit(limits(10.0, 1.0, 3.0, 2.0, 30.0, 20_000.0)),
        },
        Preset {
            id: "builtin_range",
            name: "Range reversion",
            description: "10x leverage with 2% risk per trade. 5m entries at the edges of a clear range, fixed target. A losing streak costs the most at this level. Suggests only.",
            strategy: "Look for a clear sideways range in the recent candles, one that price has turned back \
                       from on both sides. Go long near the range low or short near the range high, once a \
                       closed candle has turned back from that edge. Set the stop loss just outside the range \
                       and at least 1x atr14 from the entry, never closer just to allow a larger position. Set \
                       the take profit before the opposite edge. Skip the trade when the take profit is less \
                       than 1.5x the stop distance away, or less than five times roundTripCostPct: costs take \
                       a larger share of small moves. Do not trade when the range is breaking or atr14 shows \
                       volatility expanding, and after a stop loss wait for a new range instead of trading the \
                       same edge again. Leverage only lowers the margin used: it is never a reason to trade or \
                       to take a weaker setup. Once in a position, leave it to its stop loss and take profit. \
                       When unclear, HOLD.",
            candles: M5,
            allow_trailing_stop: false,
            learn_from_trades: true,
            risk_level: RiskLevel::High,
            risk: limits(10.0, 2.0, 6.0, 2.0, 15.0, 20_000.0),
        },
        Preset {
            id: "builtin_staged_breakout",
            name: "Staged breakout",
            description: "10x leverage with 2% risk per trade and up to 3 positions. 15m breakouts, exits in 3 trailing stages. A losing streak costs the most at this level. Paper and OKX accounts. Suggests only.",
            strategy: "Trade breakouts of the recent range. Go long when a candle has closed above its high, \
                       and short when one has closed below its low, if that candle is larger than atr14 or \
                       has clearly more volume than the ones before it. Do not chase: skip the trade when \
                       price is already more than 1x atr14 beyond the range. Exit in three trailingStages of \
                       kind SPREAD, and leave stopLoss and takeProfit null. Stage 1 closes 100 and is the way \
                       out at a loss: its callback reaches back inside the range and is at least 1.5x atr14, \
                       never smaller just to allow a larger position. Stage 2 closes 30, starts at BREAKEVEN \
                       and has a callback of about 0.8x stage 1's. Stage 3 closes 100, starts at a price \
                       about 3x stage 1's callback beyond the entry on the profitable side, and has a \
                       callback of about 0.5x stage 1's. Skip the trade if stage 3's callback is not clearly \
                       more than roundTripCostPct. Many breakouts fail: after one, wait for a new range \
                       instead of trading the same edge again. Leverage only lowers the margin used: it is \
                       never a reason to trade or to take a weaker setup. Once in a position, leave it to its \
                       stages. Do not tighten the stop loss just because price pauses, and close early only \
                       when price closes back inside the range. When unclear, HOLD.",
            candles: M15,
            // Stages replace the single trailing stop.
            allow_trailing_stop: false,
            learn_from_trades: true,
            risk_level: RiskLevel::High,
            risk: staged_exit(limits(10.0, 2.0, 6.0, 3.0, 30.0, 50_000.0)),
        },
    ]
}

/// Every built-in preset, hidden or not, in display order.
pub fn builtin_agent_templates() -> Vec<AgentTemplate> {
    presets()
        .into_iter()
        .map(|p| AgentTemplate {
            id: p.id.into(),
            name: p.name.into(),
            description: p.description.into(),
            built_in: true,
            strategy: p.strategy.into(),
            timeframe: p.candles.0.into(),
            interval_sec: p.candles.1,
            execution_mode: "SIGNAL".into(),
            risk: p.risk,
            use_news: false,
            allow_trailing_stop: p.allow_trailing_stop,
            learn_from_trades: p.learn_from_trades,
            risk_level: Some(p.risk_level),
            created_at: None,
            updated_at: None,
        })
        .collect()
}

fn template_from_row(row: &Row<'_>) -> rusqlite::Result<AgentTemplate> {
    let risk: String = row.get("risk")?;
    let risk = serde_json::from_str(&risk).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
    })?;
    let level: Option<String> = row.get("risk_level")?;
    let risk_level = level
        .map(|level| serde_json::from_value(level.into()))
        .transpose()
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
        })?;
    Ok(AgentTemplate {
        id: row.get("id")?,
        name: row.get("name")?,
        description: row.get("description")?,
        built_in: false,
        strategy: row.get("strategy")?,
        timeframe: row.get("timeframe")?,
        interval_sec: row.get("interval_sec")?,
        execution_mode: row.get("execution_mode")?,
        risk,
        use_news: row.get::<_, i64>("use_news")? != 0,
        allow_trailing_stop: row.get::<_, i64>("allow_trailing_stop")? != 0,
        learn_from_trades: row.get::<_, i64>("learn_from_trades")? != 0,
        risk_level,
        created_at: Some(row.get("created_at")?),
        updated_at: Some(row.get("updated_at")?),
    })
}

fn hidden_ids(conn: &Connection) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare("SELECT id FROM agent_template_hidden")?;
    let ids = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(ids.collect::<Result<_, _>>()?)
}

/// The visible built-ins in preset order, then the user's templates oldest first.
pub fn list_agent_templates(conn: &Connection) -> Result<Vec<AgentTemplate>, StoreError> {
    let hidden = hidden_ids(conn)?;
    let mut out: Vec<AgentTemplate> = builtin_agent_templates()
        .into_iter()
        .filter(|t| !hidden.contains(&t.id))
        .collect();
    let mut stmt = conn.prepare("SELECT * FROM agent_templates ORDER BY created_at, id")?;
    for row in stmt.query_map([], template_from_row)? {
        out.push(row?);
    }
    Ok(out)
}

/// A visible template by id; a hidden built-in counts as absent.
pub fn get_agent_template(
    conn: &Connection,
    id: &str,
) -> Result<Option<AgentTemplate>, StoreError> {
    if id.starts_with(BUILTIN_PREFIX) {
        if hidden_ids(conn)?.iter().any(|h| h == id) {
            return Ok(None);
        }
        return Ok(builtin_agent_templates().into_iter().find(|t| t.id == id));
    }
    Ok(conn
        .query_row(
            "SELECT * FROM agent_templates WHERE id=?",
            [id],
            template_from_row,
        )
        .optional()?)
}

/// Saves a new user template under a fresh id.
pub fn insert_agent_template(
    conn: &Connection,
    id: &str,
    fields: &AgentTemplateFields,
) -> Result<AgentTemplate, StoreError> {
    debug_assert!(!id.starts_with(BUILTIN_PREFIX));
    let now = unix_ms();
    conn.execute(
        "INSERT INTO agent_templates (id,name,description,strategy,timeframe,interval_sec,\
         execution_mode,risk,use_news,allow_trailing_stop,learn_from_trades,risk_level,created_at,updated_at) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            id,
            fields.name,
            fields.description,
            fields.strategy,
            fields.timeframe,
            fields.interval_sec,
            fields.execution_mode,
            serde_json::to_string(&fields.risk)?,
            i64::from(fields.use_news),
            i64::from(fields.allow_trailing_stop),
            i64::from(fields.learn_from_trades),
            fields.risk_level.map(RiskLevel::as_str),
            now,
            now,
        ],
    )?;
    get_agent_template(conn, id)?.ok_or(StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows))
}

/// Replaces a user template's fields. Returns None when no user template has that id; built-ins
/// are never updated here.
pub fn update_agent_template(
    conn: &Connection,
    id: &str,
    fields: &AgentTemplateFields,
) -> Result<Option<AgentTemplate>, StoreError> {
    let changed = conn.execute(
        "UPDATE agent_templates SET name=?,description=?,strategy=?,timeframe=?,interval_sec=?,\
         execution_mode=?,risk=?,use_news=?,allow_trailing_stop=?,learn_from_trades=?,risk_level=?,updated_at=? WHERE id=?",
        params![
            fields.name,
            fields.description,
            fields.strategy,
            fields.timeframe,
            fields.interval_sec,
            fields.execution_mode,
            serde_json::to_string(&fields.risk)?,
            i64::from(fields.use_news),
            i64::from(fields.allow_trailing_stop),
            i64::from(fields.learn_from_trades),
            fields.risk_level.map(RiskLevel::as_str),
            unix_ms(),
            id,
        ],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    get_agent_template(conn, id)
}

/// Deletes a user template, or hides a built-in. False when no visible template has that id.
pub fn delete_agent_template(conn: &Connection, id: &str) -> Result<bool, StoreError> {
    if id.starts_with(BUILTIN_PREFIX) {
        if get_agent_template(conn, id)?.is_none() {
            return Ok(false);
        }
        conn.execute(
            "INSERT OR IGNORE INTO agent_template_hidden (id) VALUES (?)",
            [id],
        )?;
        return Ok(true);
    }
    Ok(conn.execute("DELETE FROM agent_templates WHERE id=?", [id])? > 0)
}

/// Shows every hidden built-in again; returns how many came back. User templates are untouched.
pub fn restore_builtin_agent_templates(conn: &Connection) -> Result<usize, StoreError> {
    Ok(conn.execute("DELETE FROM agent_template_hidden", [])?)
}
