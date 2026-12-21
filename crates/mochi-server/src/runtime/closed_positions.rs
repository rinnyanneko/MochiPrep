//! An exchange account's closed positions, from the exchange's own records kept in MochiPrep. The
//! `positions` table holds the paper engine's only, so it is always empty for such an account.

use std::collections::HashMap;

use mochi_core::paper::PaperStore;
use mochi_decimal::Dec;
use mochi_domain::{ExchangePositionRecord, InstrumentSpecification, PaperAccount, PositionSide};
use serde::Serialize;

use super::{execution, Runtime};
use crate::error::ApiError;

/// One row of the list. `None` is what the exchange did not report: it is shown as unknown, never
/// worked out from something else.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExchangeClosedPosition {
    id: String,
    account_id: String,
    symbol: String,
    side: Option<PositionSide>,
    max_quantity: Option<String>,
    entry_price: Option<String>,
    exit_price: Option<String>,
    /// Before fees and funding, as a paper position's.
    realized_pnl: Option<String>,
    fees_paid: Option<String>,
    funding_paid: Option<String>,
    /// The exchange's own result, a liquidation penalty included.
    net_pnl: String,
    status: &'static str,
    closed_at: i64,
}

/// `close_type` in words. The codes are listed in docs/PLUGIN_PROTOCOL.md.
fn status_of(close_type: &str) -> &'static str {
    match close_type {
        "1" => "PARTLY_CLOSED",
        "3" => "LIQUIDATED",
        "4" => "PARTLY_LIQUIDATED",
        "5" | "6" => "AUTO_DELEVERAGED",
        _ => "CLOSED",
    }
}

fn row_of(
    record: ExchangePositionRecord,
    by_symbol: &HashMap<&str, &InstrumentSpecification>,
    by_inst_id: &HashMap<String, &InstrumentSpecification>,
) -> ExchangeClosedPosition {
    // A record from before MochiPrep kept the pair has only the exchange's id for it.
    let spec = match &record.symbol {
        Some(symbol) => by_symbol.get(symbol.as_str()),
        None => by_inst_id.get(&record.inst_id),
    };
    let quantity = |contracts: &String| {
        let value = Dec::parse(&spec?.venue_contract_value).ok()?;
        Some(Dec::parse(contracts).ok()?.mul(&value).to_fixed())
    };
    ExchangeClosedPosition {
        id: format!("{}:{}", record.pos_id, record.opened_at),
        max_quantity: record.size.as_ref().and_then(quantity),
        symbol: record
            .symbol
            .or_else(|| spec.map(|spec| spec.symbol.clone()))
            .unwrap_or(record.inst_id),
        account_id: record.account_id,
        side: record.side,
        entry_price: record.entry_price,
        exit_price: record.exit_price,
        realized_pnl: record.gross_pnl,
        fees_paid: record.fees_paid,
        funding_paid: record.funding_paid,
        net_pnl: record.realized_pnl,
        status: status_of(&record.close_type),
        closed_at: record.closed_at,
    }
}

impl Runtime {
    /// The closed positions of `account`, an exchange account, latest first.
    pub fn exchange_closed_positions(
        &self,
        account: &PaperAccount,
        limit: usize,
    ) -> Result<Vec<ExchangeClosedPosition>, ApiError> {
        let records = self
            .engine()
            .store()
            .list_closed_position_records(&account.id, limit)
            .map_err(|e| self.api_error(e))?;
        let specs = self.account_specs(&account.id);
        let by_symbol = specs.iter().map(|s| (s.symbol.as_str(), s)).collect();
        let by_inst_id = execution::exchange_of(&account.venue)
            .map(|(exchange, _)| {
                specs
                    .iter()
                    .filter_map(|s| Some((self.instrument_id(&exchange, &s.symbol)?, s)))
                    .collect()
            })
            .unwrap_or_default();
        Ok(records
            .into_iter()
            .map(|record| row_of(record, &by_symbol, &by_inst_id))
            .collect())
    }
}
