//! Node's `preTradeRefusal`: the last line of defence. Every order passes here, from the UI or
//! from an agent. The checks run in Node's order and the texts are Node's, word for word.

use std::collections::HashSet;

use mochi_core::paper::validate_trailing;
use mochi_core::staged;
use mochi_decimal::Dec;
use mochi_domain::jsnum::{js_number_string, js_to_fixed};
use mochi_domain::{
    Order, OrderSide, OrderStatus, OrderType, PaperAccountConfig, PositionSide, RiskSettings,
    TrailingKind,
};

use crate::venue::VenueAdapter;

use super::protection::{stage_error, stages_at};
use super::{day_start_equity, dec, is_leg, side_text, EngineError, ExchangeEngine, Prepared};

impl ExchangeEngine {
    pub(super) fn pre_trade_refusal(
        &self,
        order: &Order,
        position: Option<PositionSide>,
        prepared: &Prepared,
    ) -> Result<Option<String>, EngineError> {
        let venue = self.deps.venue.as_ref();
        // An exit only needs a position to reduce: no arming, sync, quote or limit checks, so a
        // disarmed or unhealthy account can always get out.
        if order.reduce_only {
            let same_side = position
                .is_some_and(|side| (side == PositionSide::Long) == (order.side == OrderSide::Buy));
            if position.is_none() || same_side {
                return Ok(Some("REDUCE_ONLY_NO_POSITION: nothing to reduce".into()));
            }
            return Ok(None);
        }
        // A spec without a leverage or a maintenance margin rate is one a partial listing left
        // waiting for its brackets (Binance's): known so that a held position can be shown and
        // exited, but nothing opens or adds on a limit nobody reported. OKX and Bybit list both,
        // so their orders never meet this.
        if let Ok(spec) = prepared.registry.get(&order.symbol) {
            if spec.max_leverage == 0 || spec.maintenance_margin_rate.is_empty() {
                return Ok(Some(format!(
                    "NOT_TRADABLE_YET: {} has not reported {}'s leverage brackets yet",
                    venue.name(),
                    order.symbol
                )));
            }
        }
        // Protection the exchange cannot hold would either be silently dropped or, worse, look
        // placed while nothing guards the position. Never sent; exits returned above.
        let has = |price: &Option<String>| price.as_deref().is_some_and(|p| !p.is_empty());
        if let Some(refusal) = unsupported_protection(
            venue,
            has(&order.attached_stop_loss),
            has(&order.attached_take_profit),
            order.attached_trailing_stop.as_ref().map(|spec| spec.kind),
            !order.attached_trailing_stages.is_empty(),
        ) {
            return Ok(Some(refusal));
        }
        let limits = &prepared.limits;
        if !(self.deps.is_armed)() {
            return Ok(Some(EngineError::OpeningDisarmed.to_string()));
        }
        let (healthy, balance, sync_error, held_symbols) = {
            let healthy = self.healthy();
            let state = self.state();
            (
                healthy,
                state.balance.clone(),
                state.sync_error.clone(),
                state
                    .positions
                    .iter()
                    .map(|p| p.position.symbol.clone())
                    .collect::<Vec<_>>(),
            )
        };
        let Some(balance) = balance.filter(|_| healthy) else {
            let why = sync_error.unwrap_or_else(|| format!("no recent sync with {}", venue.name()));
            return Ok(Some(format!("EXCHANGE_NOT_SYNCED: {why}")));
        };

        let Some(quote) = (self.deps.get_quote)(&order.symbol) else {
            return Ok(Some("NO_MARKET_DATA: no quote".into()));
        };
        let age = (self.now() - quote.ts) as f64 / 1000.0;
        if age > limits.max_quote_age_sec {
            return Ok(Some(format!(
                "MARKET_DATA_STALE: quote is {}s old",
                js_to_fixed(age, 0)
            )));
        }

        if f64::from(order.leverage) > limits.max_leverage {
            return Ok(Some(format!(
                "LIMIT_LEVERAGE: {}x exceeds {}x",
                order.leverage,
                js_number_string(limits.max_leverage)
            )));
        }
        if let Some(position) = position {
            return Ok(Some(format!(
                "LIMIT_EXISTING_POSITION: already {} {}",
                side_text(position),
                order.symbol
            )));
        }
        // The previous position's algos would otherwise count as the new one's protection, or
        // close it.
        let leftover = self
            .state()
            .leftovers
            .contains(&venue.instrument_id(&order.symbol))
            || prepared.open_orders.iter().any(|o| {
                o.symbol == order.symbol && is_leg(o) && !super::protection::is_deferred(o)
            });
        if leftover {
            return Ok(Some(
                "PROTECTION_PENDING: protection from the previous position is still being cleaned up"
                    .into(),
            ));
        }
        // A resting entry takes a slot too: positions are only read back on sync, so two limit
        // entries on different pairs would otherwise both pass while resting and both fill. Each
        // pair counts once, whether it holds a position, an opening order, or both. The traded
        // pair is left out: a position there was refused above, and another entry on it adds no
        // new position. Exits (reduce-only) returned before any of this, so they never count.
        let mut symbols: HashSet<&str> = held_symbols.iter().map(String::as_str).collect();
        symbols.extend(
            prepared
                .open_orders
                .iter()
                .filter(|o| o.status == OrderStatus::Open && !o.reduce_only && !is_leg(o))
                .map(|o| o.symbol.as_str()),
        );
        symbols.remove(order.symbol.as_str());
        let open_positions = symbols.len();
        if open_positions as f64 >= limits.max_open_positions {
            return Ok(Some(format!(
                "LIMIT_POSITIONS: {open_positions} open, limit {}",
                js_number_string(limits.max_open_positions)
            )));
        }

        let reference = match (order.order_type, order.side) {
            (OrderType::Limit, _) => dec(order.price.as_deref().unwrap_or("null"))?,
            (_, OrderSide::Buy) => dec(&quote.ask)?,
            (_, OrderSide::Sell) => dec(&quote.bid)?,
        };
        let stop = order
            .attached_stop_loss
            .as_deref()
            .filter(|s| !s.is_empty());
        if stop.is_none() && limits.require_stop_loss {
            return Ok(Some(
                "LIMIT_STOP_REQUIRED: new positions must carry a stop loss".into(),
            ));
        }
        if let Some(stop) = stop {
            let value = dec(stop)?;
            let wrong = match order.side {
                OrderSide::Buy => value.gte(&reference),
                OrderSide::Sell => value.lte(&reference),
            };
            if wrong {
                return Ok(Some(format!(
                    "LIMIT_STOP_INVALID: stop {stop} is on the wrong side of {}",
                    reference.to_fixed()
                )));
            }
        }
        if let Some(target) = order
            .attached_take_profit
            .as_deref()
            .filter(|p| !p.is_empty())
        {
            let value = dec(target)?;
            let wrong = match order.side {
                OrderSide::Buy => value.lte(&reference),
                OrderSide::Sell => value.gte(&reference),
            };
            if !value.gt(&super::zero()) || wrong {
                return Ok(Some(format!(
                    "LIMIT_TARGET_INVALID: take profit {target} is on the wrong side of {}",
                    reference.to_fixed()
                )));
            }
        }
        if let Some(trailing) = &order.attached_trailing_stop {
            let side = match order.side {
                OrderSide::Buy => PositionSide::Long,
                OrderSide::Sell => PositionSide::Short,
            };
            let tick = dec(&prepared.registry.get(&order.symbol)?.price_tick)?;
            let refused = validate_trailing(side, &reference, trailing, &tick)
                .map_err(|e| EngineError::Message(e.to_string()))?;
            if let Some(refused) = refused {
                return Ok(Some(format!("INVALID_PROTECTION: {refused}")));
            }
        }

        if !order.attached_trailing_stages.is_empty() {
            let tick = dec(&prepared.registry.get(&order.symbol)?.price_tick)?;
            if let Some(refused) = stages_refusal(order, &reference, &prepared.fees, &tick)? {
                return Ok(Some(format!("INVALID_PROTECTION: {refused}")));
            }
        }

        let notional = dec(&order.quantity)?.mul(&reference);
        if notional.gt(&Dec::from_js_number(limits.max_notional)) {
            return Ok(Some(format!(
                "LIMIT_NOTIONAL: {} USDT exceeds {} USDT",
                notional.to_fixed_dp(2),
                js_number_string(limits.max_notional)
            )));
        }
        let margin = notional
            .div(&dec(&order.leverage.to_string())?)
            .map_err(|_| EngineError::Message("[DecimalError] Division by zero".into()))?;
        if margin.gt(&dec(&balance.available_balance)?) {
            return Ok(Some(format!(
                "INSUFFICIENT_MARGIN: needs {} USDT",
                margin.to_fixed_dp(2)
            )));
        }

        let equity = dec(&balance.equity)?;
        let base = dec(&day_start_equity(
            &prepared.equity,
            self.now(),
            &balance.equity,
        ))?;
        let floor = base
            .mul(&Dec::from_js_number(limits.max_daily_loss_pct))
            .div(&dec("-100")?)
            .map_err(|_| EngineError::Message("[DecimalError] Division by zero".into()))?;
        if equity.sub(&base).lte(&floor) {
            return Ok(Some(format!(
                "LIMIT_DAILY_LOSS: down {} USDT today",
                base.sub(&equity).to_fixed_dp(2)
            )));
        }
        Ok(None)
    }
}

/// Why an agent's entry is refused for its size, or None. `sized_risk_pct` is the risk per trade the
/// quantity was worked out from, and None for a quantity the owner typed. Working the loss out
/// again here instead would refuse sound entries whenever the price moved a little in between.
pub(super) fn sizing_refusal(sized_risk_pct: Option<f64>, limits: &RiskSettings) -> Option<String> {
    let sized = sized_risk_pct?;
    let allowed = limits.max_risk_per_trade_pct;
    (allowed < sized).then(|| {
        format!(
            "LIMIT_RISK: sized to risk {}% of the equity, and the account now allows {}% per trade",
            js_number_string(sized),
            js_number_string(allowed)
        )
    })
}

/// Why the trailing stages an entry asks for are refused, or None. `reference` stands in for the
/// fill's price. Each goes out after the fill on its own, so the entry must bring a fixed stop: that
/// is what holds the position until then, and if one of them is refused.
fn stages_refusal(
    order: &Order,
    reference: &Dec,
    fees: &PaperAccountConfig,
    tick: &Dec,
) -> Result<Option<String>, EngineError> {
    let plans = &order.attached_trailing_stages;
    if order.attached_trailing_stop.is_some() {
        return Ok(Some(
            "a trailing stop and trailing stages cannot be set together".into(),
        ));
    }
    if order
        .attached_stop_loss
        .as_deref()
        .is_none_or(str::is_empty)
    {
        return Ok(Some(
            "trailing stages need a stop loss sent with the entry".into(),
        ));
    }
    if let Some(refused) = staged::shape_refusal(plans.iter().map(|p| p.size_pct)) {
        return Ok(Some(refused));
    }
    let side = match order.side {
        OrderSide::Buy => PositionSide::Long,
        OrderSide::Sell => PositionSide::Short,
    };
    if let Some(refused) =
        staged::callback_refusal(side, reference, plans, &[], tick).map_err(stage_error)?
    {
        return Ok(Some(refused));
    }
    let stages = stages_at(order, reference, fees, tick)?;
    if let Some(refused) = staged::never_starts(&stages).map_err(stage_error)? {
        return Ok(Some(refused));
    }
    for stage in &stages {
        let refused = validate_trailing(side, reference, &stage.spec, tick).map_err(stage_error)?;
        if let Some(refused) = refused {
            return Ok(Some(format!("stage {}: {refused}", stage.stage)));
        }
    }
    Ok(None)
}

/// The refusal for protection the venue does not hold itself, for the legs being placed.
/// `trailing` is the kind of the trailing stop being placed, if any: a venue may hold trailing
/// stops by ratio only (Binance), so a spread one would otherwise be sent as something else.
/// `stages` is whether any of them is a trailing stage: a venue with room for one trailing stop per
/// position (Bybit) would let each replace the last.
pub(super) fn unsupported_protection(
    venue: &dyn VenueAdapter,
    stop_loss: bool,
    take_profit: bool,
    trailing: Option<TrailingKind>,
    stages: bool,
) -> Option<String> {
    let held = venue.capabilities().native_protection;
    let missing = if stop_loss && !held.stop_loss {
        "stop losses"
    } else if take_profit && !held.take_profit {
        "take profits"
    } else if trailing.is_some() && !held.trailing {
        "trailing stops"
    } else if trailing == Some(TrailingKind::Spread) && !held.trailing_spread {
        "trailing stops by price distance"
    } else if stages && !held.trailing_stages {
        "trailing stages"
    } else {
        return None;
    };
    Some(format!(
        "UNSUPPORTED_PROTECTION: {} does not hold {missing}",
        venue.name()
    ))
}
