//! What an agent that learns from past trades is shown about a pair: what a trade costs, and
//! what its own closed positions made. Every number is computed here from stored results; no
//! model wrote any of it, and none of it is a forecast.

use mochi_ai::{PastTrades, RecentTrade, TradeSummary, TradingCosts};
use mochi_core::performance::win_rate_pct;
use mochi_decimal::Dec;
use mochi_domain::{AccountVenue, PaperAccount, PaperAccountConfig};
use mochi_store::rows;

use super::attribution::{decimal, pair_result, shares_pair, to_number, ClosedTrade};
use super::Runtime;
use crate::error::ApiError;

/// How many of the pair's newest closed positions count.
const WINDOW: usize = 30;
/// How many of them are listed one by one.
const RECENT: usize = 5;
/// Below this many, a win rate or an average says more about luck than about the agent.
const ENOUGH: usize = 10;

impl Runtime {
    /// `now` is the market's time, so a replay never shows a trade that closes later on the tape.
    pub(super) fn past_trades(
        &self,
        agent: &rows::Agent,
        now: i64,
    ) -> Result<PastTrades, ApiError> {
        let account = self.require_account(&agent.account_id)?;
        let costs = trading_costs(&account.config)?;
        // A record that cannot be read leaves the costs, which need no history.
        let closed = self.closed_trades(&account, agent, now).unwrap_or_default();
        Ok(past_trades(costs, closed))
    }

    /// The agent's own closed positions in its pair, newest first. Empty when there are none it
    /// can claim: another agent trades the pair on the account, or the exchange keeps no history
    /// that tells whose a position was (Bybit and Binance).
    fn closed_trades(
        &self,
        account: &PaperAccount,
        agent: &rows::Agent,
        now: i64,
    ) -> Result<Vec<ClosedTrade>, ApiError> {
        let agents = rows::list_agents(self.connection()).map_err(|e| self.api_error(e))?;
        if shares_pair(account, agent, &agents, &agent.symbol) {
            return Ok(Vec::new());
        }
        let AccountVenue::Exchange { exchange, .. } = &account.venue else {
            return rows::agent_closed_paper_trades(
                self.connection(),
                &account.id,
                &agent.id,
                &agent.symbol,
                now,
                WINDOW,
            )
            .map_err(|e| self.api_error(e))?
            .into_iter()
            .map(|trade| {
                Ok(ClosedTrade {
                    long: trade.side == "LONG",
                    opened_at: trade.opened_at,
                    closed_at: trade.closed_at,
                    net: decimal(&trade.realized_pnl)?
                        .sub(&decimal(&trade.fees_paid)?)
                        .sub(&decimal(&trade.funding_paid)?),
                })
            })
            .collect();
        };
        let Some(inst_id) = self.instrument_id(exchange, &agent.symbol) else {
            return Ok(Vec::new());
        };
        let mut closed = pair_result(self, account, agent, &agent.symbol, &inst_id)?
            .map(|pair| pair.closed)
            .unwrap_or_default();
        closed.sort_by_key(|trade| std::cmp::Reverse(trade.closed_at));
        closed.truncate(WINDOW);
        Ok(closed)
    }
}

/// The rates the risk engine sizes with, as percentages of the price.
fn trading_costs(config: &PaperAccountConfig) -> Result<TradingCosts, ApiError> {
    let int = Dec::from_js_number;
    let taker = decimal(&config.taker_fee_rate)?.mul(&int(100.0));
    let round_trip = taker.mul(&int(2.0));
    // A basis point is 0.01%, and both legs slip.
    let slippage = decimal(&config.slippage_bps)?.mul(&decimal("0.02")?);
    Ok(TradingCosts {
        taker_fee_pct: to_number(&taker),
        round_trip_fee_pct: to_number(&round_trip),
        round_trip_cost_pct: to_number(&round_trip.add(&slippage)),
    })
}

/// `closed` is newest first and already cut to the window.
fn past_trades(costs: TradingCosts, closed: Vec<ClosedTrade>) -> PastTrades {
    let all: Vec<&ClosedTrade> = closed.iter().collect();
    let side = |long: bool| -> Vec<&ClosedTrade> {
        closed.iter().filter(|trade| trade.long == long).collect()
    };
    let enough = closed.len() >= ENOUGH;
    PastTrades {
        costs,
        closed_trades: closed.len(),
        summary: enough.then(|| summary(&all)).flatten(),
        long: enough.then(|| summary(&side(true))).flatten(),
        short: enough.then(|| summary(&side(false))).flatten(),
        recent: closed
            .iter()
            .take(RECENT)
            .map(|trade| RecentTrade {
                side: if trade.long { "LONG" } else { "SHORT" }.into(),
                minutes_held: minutes(trade),
                net_pnl: money(&trade.net),
            })
            .collect(),
    }
}

/// `None` for no trades, as for the shorts of an agent that only ever bought.
fn summary(trades: &[&ClosedTrade]) -> Option<TradeSummary> {
    if trades.is_empty() {
        return None;
    }
    let net: Vec<f64> = trades.iter().map(|trade| to_number(&trade.net)).collect();
    let mut held: Vec<f64> = trades.iter().map(|trade| minutes(trade)).collect();
    held.sort_by(f64::total_cmp);
    let zero = Dec::from_js_number(0.0);
    Some(TradeSummary {
        trades: trades.len(),
        win_rate_pct: win_rate_pct(&net)?.round(),
        net_pnl: money(&sum(trades.iter().copied())),
        average_win: average(trades.iter().copied().filter(|t| t.net.gt(&zero))),
        average_loss: average(trades.iter().copied().filter(|t| t.net.lt(&zero))),
        median_minutes_held: (held[(held.len() - 1) / 2] + held[held.len() / 2]) / 2.0,
    })
}

fn sum<'a>(trades: impl Iterator<Item = &'a ClosedTrade>) -> Dec {
    trades.fold(Dec::from_js_number(0.0), |total, trade| {
        total.add(&trade.net)
    })
}

/// `None` when no trade counts, so an agent that never won is not shown an average win of 0.
fn average<'a>(trades: impl Iterator<Item = &'a ClosedTrade>) -> Option<String> {
    let trades: Vec<_> = trades.collect();
    let count = Dec::from_js_number(trades.len() as f64);
    Some(money(&sum(trades.into_iter()).div(&count).ok()?))
}

/// Four decimals: small accounts make and lose cents.
fn money(value: &Dec) -> String {
    value.to_decimal_places(4).to_fixed()
}

fn minutes(trade: &ClosedTrade) -> f64 {
    (trade.closed_at.saturating_sub(trade.opened_at) as f64 / 60_000.0).round()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trade(long: bool, minutes: i64, net: &str) -> ClosedTrade {
        ClosedTrade {
            long,
            opened_at: 0,
            closed_at: minutes * 60_000,
            net: Dec::parse(net).unwrap(),
        }
    }
    fn costs() -> TradingCosts {
        trading_costs(&mochi_domain::default_account_config()).unwrap()
    }

    #[test]
    fn costs_are_percentages_of_the_price() {
        let costs = costs();
        assert_eq!(costs.taker_fee_pct, 0.05);
        assert_eq!(costs.round_trip_fee_pct, 0.1);
        // Plus one basis point of slippage on each leg.
        assert_eq!(costs.round_trip_cost_pct, 0.12);
    }

    #[test]
    fn a_few_trades_are_listed_but_not_summed_up() {
        let nine = (0..9).map(|_| trade(true, 3, "-1")).collect();
        let past = past_trades(costs(), nine);
        assert_eq!(past.closed_trades, 9);
        assert!(past.summary.is_none() && past.long.is_none() && past.short.is_none());
        assert_eq!(past.recent.len(), RECENT);
        assert_eq!(past.recent[0].net_pnl, "-1");
    }

    #[test]
    fn a_side_never_traded_has_no_summary() {
        let past = past_trades(costs(), (0..10).map(|_| trade(true, 3, "-1")).collect());
        assert_eq!(past.long, past.summary);
        assert!(past.long.is_some() && past.short.is_none());
    }

    #[test]
    fn ten_trades_are_summed_up_whole_and_by_side() {
        let mut trades: Vec<_> = (0..4).map(|_| trade(true, 10, "0.1")).collect();
        trades.extend((0..6).map(|_| trade(false, 20, "-0.2")));
        let past = past_trades(costs(), trades);
        let all = past.summary.unwrap();
        assert_eq!(all.trades, 10);
        assert_eq!(all.win_rate_pct, 40.0);
        assert_eq!(all.net_pnl, "-0.8");
        assert_eq!(all.average_win.as_deref(), Some("0.1"));
        assert_eq!(all.average_loss.as_deref(), Some("-0.2"));
        assert_eq!(all.median_minutes_held, 20.0);
        // No long lost and no short won: there is no average to show, rather than 0.
        assert_eq!(past.long.unwrap().average_loss, None);
        assert_eq!(past.short.unwrap().average_win, None);
    }
}
