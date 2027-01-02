//! The tables later plans own (agents, AI providers, decisions, saved OKX keys), read as the
//! Node store reads them (`apps/server/src/db/store.ts`), so the server can answer the web app's
//! refetches with what the database really holds.
//!
//! Internal configuration/key access and writes are re-exported from `ai`; browser-facing
//! provider views below deliberately omit all credential values.

use mochi_domain::jsnum::js_number_raw;
use rusqlite::types::Type;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

pub use crate::ai::*;
pub use crate::pair_scans::*;
use serde_json::value::RawValue;
use serde_json::Value;

use crate::StoreError;

/// The id the removed mock AI provider had in every database.
pub const MOCK_PROVIDER_ID: &str = "mock";

/// An agent as `toAgent` maps its row, keys in that order. `risk` is the stored JSON as written:
/// Node parses and re-serialises the text it wrote with `JSON.stringify`, which gives it back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub provider_id: String,
    pub model: String,
    /// The first of `symbols`, kept for readers that know one pair per agent. Empty for an agent
    /// that chooses its own pairs and has none.
    pub symbol: String,
    /// Every pair the agent trades, `symbol` first. Empty means just `symbol`, or with
    /// `auto_pairs` no pair at all.
    #[serde(default)]
    pub symbols: Vec<String>,
    pub timeframe: String,
    pub strategy: String,
    pub account_id: String,
    pub risk: Box<RawValue>,
    pub interval_sec: i64,
    pub execution_mode: String,
    pub use_news: bool,
    pub allow_trailing_stop: bool,
    /// The owner's switch: the model is shown this agent's own closed trades and the trading
    /// costs. Written only when on, so an agent without it reads as it did before the switch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub learn_from_trades: bool,
    /// The agent chooses its own pairs. Written only when on, like the switch above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_pairs: Option<AutoPairs>,
    pub status: String,
    pub running: bool,
    pub next_run_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub status_detail: Option<String>,
    pub consecutive_errors: i64,
    pub is_demo: bool,
    pub created_at: i64,
}

impl Agent {
    /// Sets the pairs the agent trades, with `symbol` as the first, or empty with none.
    pub fn set_pairs(&mut self, symbols: Vec<String>) {
        self.symbol = symbols.first().cloned().unwrap_or_default();
        self.symbols = symbols;
    }
}

/// How an agent chooses its own pairs, and where its scans stand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoPairs {
    pub max_pairs: u32,
    pub scan_hours: u32,
    /// Pairs a scan never picks.
    pub exclude: Vec<String>,
    /// When the next scan is due. `None`: now.
    #[serde(default)]
    pub next_scan_at: Option<i64>,
    /// Scans that failed in a row.
    #[serde(default)]
    pub failures: u32,
    /// Pairs a scan dropped that still have a position or an order. The agent may only close or
    /// protect these, and each goes once nothing of it is left.
    #[serde(default)]
    pub leaving: Vec<String>,
    /// Why the last scan failed.
    #[serde(default)]
    pub problem: Option<String>,
}

/// `providerViews()`: the provider config without its extra-header values (they can hold
/// credentials), plus the header names and whether a key is saved. Keys in Node's order.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub base_url: Option<String>,
    pub default_model: String,
    /// REAL columns, written as JS writes the number (`10`, not `10.0`).
    pub input_price_per_m_tok: Option<Box<RawValue>>,
    pub output_price_per_m_tok: Option<Box<RawValue>>,
    pub created_at: i64,
    pub header_names: Vec<String>,
    pub requires_key: bool,
    pub has_key: bool,
}

/// `decisionStats(agentId)`.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionStats {
    pub count: usize,
    /// The JS-number sum of every `estimatedCost` that is not null; `None` when all are null.
    pub estimated_cost: Option<f64>,
}

/// Decode an agent row using the persisted JSON contracts shared with Node.
pub(crate) fn agent_from_row(row: &Row<'_>) -> rusqlite::Result<Agent> {
    let risk = RawValue::from_string(row.get("risk")?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
    })?;
    let symbol: String = row.get("symbol")?;
    let mut symbols: Vec<String> = serde_json::from_str(&row.get::<_, String>("symbols")?)
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
        })?;
    let auto_pairs: Option<AutoPairs> = row
        .get::<_, Option<String>>("auto_pairs")?
        .map(|text| serde_json::from_str(&text))
        .transpose()
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
        })?;
    // A row written before agents had several pairs, or by a test that sets only `symbol`. An
    // agent that chooses its own pairs may really have none.
    if symbols.is_empty() && auto_pairs.is_none() {
        symbols.push(symbol.clone());
    }
    Ok(Agent {
        id: row.get("id")?,
        name: row.get("name")?,
        provider_id: row.get("provider_id")?,
        model: row.get("model")?,
        symbol,
        symbols,
        timeframe: row.get("timeframe")?,
        strategy: row.get("strategy")?,
        account_id: row.get("account_id")?,
        risk,
        interval_sec: row.get("interval_sec")?,
        execution_mode: row.get("execution_mode")?,
        use_news: row.get::<_, i64>("use_news")? != 0,
        allow_trailing_stop: row.get::<_, i64>("allow_trailing_stop")? != 0,
        learn_from_trades: row.get::<_, i64>("learn_from_trades")? != 0,
        auto_pairs,
        status: row.get("status")?,
        running: row.get::<_, i64>("running")? != 0,
        next_run_at: row.get("next_run_at")?,
        last_run_at: row.get("last_run_at")?,
        status_detail: row.get("status_detail")?,
        consecutive_errors: row.get("consecutive_errors")?,
        is_demo: row.get::<_, i64>("is_demo")? != 0,
        created_at: row.get("created_at")?,
    })
}

/// `listAgents()`: oldest first.
pub fn list_agents(conn: &Connection) -> Result<Vec<Agent>, StoreError> {
    let mut stmt = conn.prepare("SELECT * FROM agents ORDER BY created_at, id")?;
    let agents = stmt.query_map([], agent_from_row)?;
    Ok(agents.collect::<Result<_, _>>()?)
}

/// `providerViews()`. `has_vault` decides what "has a key" means: Node loads plaintext keys at
/// start only when no master password is set, so with a vault only the mock provider (which
/// needs none) has a key here. While unlocked the runtime marks the keys it has loaded.
pub fn list_provider_views(
    conn: &Connection,
    has_vault: bool,
) -> Result<Vec<ProviderView>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT p.id, p.name, p.kind, p.base_url, p.default_model, p.input_price, p.output_price,
                p.extra_headers, p.created_at,
                EXISTS(SELECT 1 FROM provider_keys k WHERE k.provider_id = p.id) AS has_plain_key
         FROM providers p ORDER BY p.created_at, p.id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>("id")?,
            row.get::<_, String>("name")?,
            row.get::<_, String>("kind")?,
            row.get::<_, Option<String>>("base_url")?,
            row.get::<_, String>("default_model")?,
            row.get::<_, Option<f64>>("input_price")?,
            row.get::<_, Option<f64>>("output_price")?,
            row.get::<_, String>("extra_headers")?,
            row.get::<_, i64>("created_at")?,
            row.get::<_, bool>("has_plain_key")?,
        ))
    })?;
    let mut views = Vec::new();
    for row in rows {
        let (id, name, kind, base_url, default_model, input, output, headers, created_at, plain) =
            row?;
        let is_mock = kind == "MOCK";
        views.push(ProviderView {
            header_names: header_names(&headers)?,
            requires_key: !is_mock,
            has_key: is_mock || (plain && !has_vault),
            id,
            name,
            kind,
            base_url,
            default_model,
            input_price_per_m_tok: input.map(js_number_raw),
            output_price_per_m_tok: output.map(js_number_raw),
            created_at,
        });
    }
    Ok(views)
}

/// `Object.keys(extraHeaders)`, in the order they were saved. (JS would list integer-like names
/// first; header names are tokens the schema lowercases, and none of the ones gateways use are
/// numbers.)
fn header_names(json: &str) -> Result<Vec<String>, StoreError> {
    let headers: serde_json::Map<String, Value> = serde_json::from_str(json)?;
    Ok(headers.keys().cloned().collect())
}

/// Each `body` is the record Node wrote with `JSON.stringify`, so it goes out as it is.
pub(crate) fn bodies(
    stmt: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<Box<RawValue>>, StoreError> {
    let texts = stmt.query_map(params, |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for text in texts {
        out.push(RawValue::from_string(text?)?);
    }
    Ok(out)
}

/// `listPendingSignals()`: suggestions waiting for the owner, newest first.
pub fn list_pending_signals(conn: &Connection) -> Result<Vec<Box<RawValue>>, StoreError> {
    let mut stmt =
        conn.prepare("SELECT body FROM decisions WHERE outcome='SIGNAL' ORDER BY ts DESC")?;
    bodies(&mut stmt, [])
}

/// `listDecisions({ agentId?, limit })`: newest first.
pub fn list_decisions(
    conn: &Connection,
    agent_id: Option<&str>,
    limit: usize,
) -> Result<Vec<Box<RawValue>>, StoreError> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    match agent_id {
        Some(agent_id) => {
            let mut stmt = conn.prepare(
                "SELECT body FROM decisions WHERE agent_id=? ORDER BY ts DESC, rowid DESC LIMIT ?",
            )?;
            bodies(&mut stmt, rusqlite::params![agent_id, limit])
        }
        None => {
            let mut stmt =
                conn.prepare("SELECT body FROM decisions ORDER BY ts DESC, rowid DESC LIMIT ?")?;
            bodies(&mut stmt, [limit])
        }
    }
}

/// `decisionStats(agentId)`: how many decisions, and their summed cost as JS sums it
/// (`cost += Number(estimatedCost)`, in floating point, as the arena shows it).
pub fn decision_stats(conn: &Connection, agent_id: &str) -> Result<DecisionStats, StoreError> {
    let mut stmt = conn.prepare("SELECT body FROM decisions WHERE agent_id=?")?;
    let texts = stmt.query_map([agent_id], |row| row.get::<_, String>(0))?;
    let (count, estimated_cost) = count_and_cost(texts)?;
    Ok(DecisionStats {
        count,
        estimated_cost,
    })
}

/// How many records, and the JS-number sum of every `estimatedCost` that is not null.
pub(crate) fn count_and_cost(
    texts: impl Iterator<Item = rusqlite::Result<String>>,
) -> Result<(usize, Option<f64>), StoreError> {
    let mut count = 0;
    let mut cost: Option<f64> = None;
    for text in texts {
        count += 1;
        let record: Value = serde_json::from_str(&text?)?;
        // Node skips only an explicit null; anything else goes through Number(), so a missing
        // cost is NaN there too (records always have the key).
        let value = match record.get("estimatedCost") {
            Some(Value::Null) => continue,
            Some(Value::String(s)) => js_number_from_string(s),
            Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
            _ => f64::NAN,
        };
        cost = Some(cost.unwrap_or(0.0) + value);
    }
    Ok((count, cost))
}

pub struct AgentExecution {
    pub agent_id: String,
    pub at: i64,
    pub side: String,
    pub reduce_only: bool,
}

/// Keep deleted or moved agents' executions in the result. The immutable order owns the evidence,
/// independent of any current agent configuration or local aggregate fill.
pub fn agent_executions(
    conn: &Connection,
    account_id: &str,
    symbol: &str,
) -> Result<Vec<AgentExecution>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT orders.agent_id, fills.executed_at, orders.side, orders.reduce_only
         FROM exchange_order_executions AS fills JOIN orders ON orders.id = fills.order_id
         WHERE orders.account_id=? AND orders.symbol=? AND orders.agent_id IS NOT NULL
         ORDER BY fills.executed_at",
    )?;
    let rows = stmt.query_map(params![account_id, symbol], |row| {
        Ok(AgentExecution {
            agent_id: row.get(0)?,
            at: row.get(1)?,
            side: row.get(2)?,
            reduce_only: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// One closed paper position, its money as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedPaperTrade {
    pub side: String,
    pub opened_at: i64,
    pub closed_at: i64,
    pub realized_pnl: String,
    pub fees_paid: String,
    pub funding_paid: String,
}

/// The pair's positions in a paper account that closed by `now` and that only this agent's
/// orders opened or added to, newest first. The ledger says which order did: every fill that
/// opens exposure locks margin under its position. `now` matters in a replay, where a position
/// can have closed later on the tape than the moment being decided.
pub fn agent_closed_paper_trades(
    conn: &Connection,
    account_id: &str,
    agent_id: &str,
    symbol: &str,
    now: i64,
    limit: usize,
) -> Result<Vec<ClosedPaperTrade>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT p.side, p.opened_at, p.closed_at, p.realized_pnl, p.fees_paid, p.funding_paid
         FROM positions p
         JOIN ledger_events l ON l.position_id = p.id AND l.type = 'MARGIN_LOCK'
         LEFT JOIN orders o ON o.id = l.order_id
         WHERE p.account_id=? AND p.symbol=? AND p.status<>'OPEN' AND p.closed_at<=?
         GROUP BY p.id
         HAVING SUM(o.agent_id IS NOT ?) = 0
         ORDER BY p.closed_at DESC, p.opened_at DESC LIMIT ?",
    )?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![account_id, symbol, now, agent_id, limit], |row| {
        Ok(ClosedPaperTrade {
            side: row.get(0)?,
            opened_at: row.get(1)?,
            closed_at: row.get(2)?,
            realized_pnl: row.get(3)?,
            fees_paid: row.get(4)?,
            funding_paid: row.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// How many fills the agent's own orders in the account had.
pub fn count_agent_fills(
    conn: &Connection,
    account_id: &str,
    agent_id: &str,
) -> Result<usize, StoreError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM fills JOIN orders ON orders.id = fills.order_id
         WHERE fills.account_id=? AND orders.agent_id=?",
        params![account_id, agent_id],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
}

/// Stored costs use Node's `Number(text)` rules, including JS whitespace and radix prefixes.
fn js_number_from_string(text: &str) -> f64 {
    mochi_domain::jsnum::js_string_to_number(text)
}

/// `hasSealedExchangeCredentials(accountId)`: the owner saved this account's OKX keys, sealed by
/// the master password. Only the row's presence is read.
pub fn has_sealed_exchange_credentials(
    conn: &Connection,
    account_id: &str,
) -> Result<bool, StoreError> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sealed_exchange_credentials WHERE account_id=?",
            [account_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether the removed demo mode left anything behind: its setting, or rows it marked.
pub fn has_legacy_demo(conn: &Connection) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key='demo.active')
             OR EXISTS(SELECT 1 FROM agents WHERE is_demo=1)
             OR EXISTS(SELECT 1 FROM accounts WHERE is_demo=1)",
        [],
        |row| row.get(0),
    )?)
}

/// The mock AI is gone. Its row, which every database used to have, is deleted unless one of the
/// user's agents still points at it; then it stays, renamed, so the agent shows what to replace.
/// Such an agent cannot run: the runtime refuses the MOCK kind.
pub fn remove_unused_mock_provider(conn: &Connection) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM providers WHERE kind='MOCK'
         AND NOT EXISTS (SELECT 1 FROM agents WHERE agents.provider_id=providers.id)",
        [],
    )?;
    conn.execute(
        "UPDATE providers SET name='Mock AI (removed)' WHERE kind='MOCK'",
        [],
    )?;
    Ok(())
}

/// `runner.disarmAfterRestart()`: agents never survive the process, so one that was scheduled
/// or mid-cycle when it stopped is paused until the owner starts it again. Returns how many.
pub fn pause_agents_after_restart(conn: &Connection) -> Result<usize, StoreError> {
    Ok(conn.execute(
        "UPDATE agents SET running=0, status='PAUSED', next_run_at=NULL,
                status_detail='Paused because the backend restarted'
         WHERE running<>0 OR status IN ('ANALYZING','EXECUTING')",
        [],
    )?)
}
