//! Which closed and open exchange positions are an agent's own. The Arena's results and the
//! track record an agent is shown read the same rule, so they can never disagree.

use mochi_core::paper::PaperStore;
use mochi_decimal::Dec;
use mochi_domain::PaperAccount;
use mochi_store::rows;

use super::Runtime;
use crate::error::ApiError;

/// One closed position of an agent.
#[derive(Debug, Clone)]
pub struct ClosedTrade {
    pub long: bool,
    pub opened_at: i64,
    pub closed_at: i64,
    /// After fees and funding.
    pub net: Dec,
}

/// What one pair of an exchange agent made.
pub struct PairResult {
    pub realized: Dec,
    pub unrealized: Dec,
    pub realized_available: bool,
    pub unrealized_available: bool,
    /// The attributed positions that fully closed, in the order they were opened.
    pub closed: Vec<ClosedTrade>,
    /// The last sync of an attributed position that is still open.
    pub open_until: Option<i64>,
}

/// Whether another agent trades `symbol` on the same account: one-way position mode nets both
/// agents' trades into one OKX position, so neither owns its result.
pub fn shares_pair(
    account: &PaperAccount,
    agent: &rows::Agent,
    agents: &[rows::Agent],
    symbol: &str,
) -> bool {
    agents.iter().any(|other| {
        other.id != agent.id
            && other.account_id == account.id
            && other.symbols.iter().any(|s| s == symbol)
    })
}

/// One pair of an exchange agent that no other agent trades; `inst_id` is the exchange's id
/// for it. `None` when another agent's fills fall in one of its positions, so the agent does not
/// own its result.
pub fn pair_result(
    runtime: &Runtime,
    account: &PaperAccount,
    agent: &rows::Agent,
    symbol: &str,
    inst_id: &str,
) -> Result<Option<PairResult>, ApiError> {
    let conn = runtime.connection();

    let executions =
        rows::agent_executions(conn, &account.id, symbol).map_err(|e| runtime.api_error(e))?;
    let open: Vec<_> = runtime
        .exchange_open_results(&account.id)
        .unwrap_or_default()
        .into_iter()
        .filter(|o| o.symbol == symbol)
        .collect();
    let history = runtime
        .engine()
        .store()
        .list_position_records(&account.id, inst_id, 0)
        .map_err(|e| runtime.api_error(e))?;

    struct Lifetime<'a> {
        opened_at: i64,
        until: i64,
        opening_side: Option<&'a str>,
        realized: Option<&'a str>,
        unrealized: Option<&'a str>,
        completed: bool,
    }
    let mut lifetimes: Vec<_> = history
        .iter()
        .filter(|record| record.opening_side.is_some())
        .filter(|record| {
            !open
                .iter()
                .any(|o| o.pos_id == record.pos_id && o.opened_at == Some(record.opened_at))
        })
        .map(|record| {
            let completed = matches!(record.close_type.as_str(), "2" | "3" | "6");
            Lifetime {
                opened_at: record.opened_at,
                until: record.closed_at,
                opening_side: record.opening_side.as_deref(),
                realized: Some(&record.realized_pnl),
                // A partial close records realized P&L but needs the live position
                // snapshot to know what the remainder is worth.
                unrealized: completed.then_some("0"),
                completed,
            }
        })
        .collect();
    lifetimes.extend(open.iter().filter_map(|position| {
        Some(Lifetime {
            opened_at: position.opened_at?,
            until: position.updated_at?,
            opening_side: Some(position.opening_side.as_deref()?),
            realized: position.realized_pnl.as_deref(),
            unrealized: position.unrealized_pnl.as_deref(),
            completed: false,
        })
    }));
    lifetimes.sort_by_key(|position| position.opened_at);

    let zero = || Dec::parse("0").expect("0 is a decimal");
    let mut result = PairResult {
        realized: zero(),
        unrealized: zero(),
        realized_available: true,
        unrealized_available: true,
        closed: Vec::new(),
        open_until: None,
    };
    let mut prior_end = 0_i64;
    for (index, position) in lifetimes.iter().enumerate() {
        // Discard evidence in the overlap of two lifetimes, including a same-ms boundary.
        let start = position.opened_at.max(prior_end.saturating_add(1));
        prior_end = prior_end.max(position.until);
        let end = lifetimes.get(index + 1).map_or(position.until, |next| {
            position.until.min(next.opened_at.saturating_sub(1))
        });
        if position.opened_at < agent.created_at || start > end {
            continue;
        }
        let Some(opening_side) = position.opening_side else {
            continue;
        };
        let first = executions.partition_point(|trade| trade.at < start);
        let last = executions.partition_point(|trade| trade.at <= end);
        let trades = &executions[first..last];
        if !trades.iter().any(|trade| {
            trade.agent_id == agent.id && !trade.reduce_only && trade.side == opening_side
        }) {
            continue;
        }
        // Ambiguous boundary fills cannot establish ownership, but possible co-participation
        // from another agent is enough to withhold the entire position's P&L.
        let possible_start = executions.partition_point(|trade| trade.at < position.opened_at);
        let possible_end = executions.partition_point(|trade| trade.at <= position.until);
        if executions[possible_start..possible_end]
            .iter()
            .any(|trade| trade.agent_id != agent.id)
        {
            return Ok(None);
        }
        if !position.completed {
            result.open_until = result.open_until.max(Some(position.until));
        }
        if let Some(open_pnl) = position.unrealized {
            result.unrealized = result.unrealized.add(&decimal(open_pnl)?);
        } else {
            result.unrealized_available = false;
        }
        let Some(realized_pnl) = position.realized else {
            result.realized_available = false;
            continue;
        };
        let value = decimal(realized_pnl)?;
        // An open position's `until` is its last sync, not when anything was realized: its
        // realized part shows only in the curve's final total, never as a dated close.
        if position.completed {
            result.closed.push(ClosedTrade {
                long: opening_side == "BUY",
                opened_at: position.opened_at,
                closed_at: position.until,
                net: value.clone(),
            });
        }
        result.realized = result.realized.add(&value);
    }
    Ok(Some(result))
}

/// A stored money string as a decimal. Every one was written by the engine, so a failure is a
/// corrupt row, reported as Node would report the throw.
pub fn decimal(text: &str) -> Result<Dec, ApiError> {
    Dec::parse(text)
        .map_err(|_| ApiError::bad_request(format!("[DecimalError] Invalid argument: {text}")))
}

/// decimal.js `toNumber()`: the nearest double to the exact value.
pub fn to_number(value: &Dec) -> f64 {
    value.to_fixed().parse().unwrap_or(f64::NAN)
}
