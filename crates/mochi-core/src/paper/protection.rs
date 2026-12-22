//! Replacing and cancelling protection orders, and closing orders.

use mochi_decimal::Dec;
use mochi_domain::{
    EntryOrderType, Order, OrderRequest, OrderStatus, OrderType, Position, PositionSide,
    Protection, StagePlan, StageStart, TrailingStage, TrailingStopSpec,
};

use super::engine::PaperExecutionEngine;
use super::store::PaperStore;
use super::types::{
    closing_side, dec, given, math_error, resolve_stages, same_trailing, stage_of,
    trailing_spec_of, zero, EngineError, EngineEvent,
};
use crate::staged;

/// A trail that rested: its spec, the percent it closes and its extreme (None: not active).
type Rested = (TrailingStopSpec, u32, Option<String>);

impl<S: PaperStore> PaperExecutionEngine<S> {
    /// Cancels every protection order on the position and creates the requested ones. `last` is
    /// the last price of the quote in hand: a trailing stop without an activation price starts
    /// tracking there. An unchanged trailing stop keeps the extreme it had tracked, so restating it
    /// (to change only the stop-loss, say) never loosens its trigger or puts an activated one back
    /// to sleep. An unchanged stage is left in place altogether: its size was fixed when it was
    /// made, and must not be worked out again from what a filled stage left of the position.
    pub(super) fn replace_protection(
        &self,
        position: &Position,
        protection: &Protection,
        last: &str,
        ts: i64,
    ) -> Result<(), EngineError> {
        let (rested, kept) = self.take_down_protection(position, protection, ts)?;
        let market = self.require_account(&position.account_id)?.market();
        let instrument = self.instrument(&market, &position.symbol)?;
        let make = |order_type: OrderType,
                    trigger: Option<&str>,
                    trailing: Option<(&TrailingStopSpec, Option<String>)>,
                    stage: Option<&TrailingStage>|
         -> Result<(), EngineError> {
            // The protect id is drawn before the order id, as in the TS object literal.
            let request = OrderRequest {
                trailing_stages: Vec::new(),
                account_id: position.account_id.clone(),
                client_order_id: self.next_id("protect"),
                symbol: position.symbol.clone(),
                side: closing_side(position.side),
                order_type: EntryOrderType::Market,
                quantity: position.quantity.clone(),
                price: None,
                leverage: position.leverage,
                reduce_only: Some(true),
                stop_loss: None,
                take_profit: None,
                trailing_stop: None,
                agent_id: None,
                decision_id: None,
            };
            let mut order = Order {
                order_type,
                trigger_price: trigger.map(str::to_string),
                close_position: true,
                ..self.build_order(&request, ts)
            };
            if let Some((spec, extreme)) = trailing {
                order.trailing_kind = Some(spec.kind);
                order.trailing_callback = Some(spec.callback.clone());
                order.trailing_activation_price = spec.activation_price.clone();
                order.trailing_extreme = extreme;
            }
            if let Some(stage) = stage {
                order.trailing_stage = Some(stage.stage);
                order.trailing_size_pct = Some(stage.size_pct);
                if stage.size_pct < 100 {
                    let part = self.stage_part(position, stage.size_pct)?;
                    order.quantity = part.to_fixed();
                    if part.lt(&dec(&instrument.min_quantity)?) || part.is_zero() {
                        // Left out rather than rounded up: a bigger partial close is not what was
                        // asked for. The row is kept so the owner can see why.
                        order.status = OrderStatus::Rejected;
                        order.reject_reason =
                            Some(format!("Stage {} is below the minimum size", stage.stage));
                    }
                }
            }
            self.store.insert_order(&order)?;
            self.queue(EngineEvent::Order { order });
            Ok(())
        };
        if let Some(stop) = given(&protection.stop_loss) {
            make(OrderType::StopMarket, Some(stop), None, None)?;
        }
        if let Some(target) = given(&protection.take_profit) {
            make(OrderType::TakeProfitMarket, Some(target), None, None)?;
        }
        let extreme_of = |spec: &TrailingStopSpec, size: u32| -> Result<_, EngineError> {
            for (was, was_size, extreme) in rested.iter().rev() {
                if *was_size == size && same_trailing(was, spec)? {
                    return Ok(extreme.clone());
                }
            }
            Ok(match spec.activation_price {
                None => Some(dec(last)?.to_fixed()),
                Some(_) => None,
            })
        };
        if let Some(spec) = &protection.trailing_stop {
            let trailing = Some((spec, extreme_of(spec, 100)?));
            make(OrderType::TrailingStopMarket, None, trailing, None)?;
        }
        for stage in &protection.trailing_stages {
            if !kept.contains(&stage.stage) {
                let trailing = Some((&stage.spec, extreme_of(&stage.spec, stage.size_pct)?));
                make(OrderType::TrailingStopMarket, None, trailing, Some(stage))?;
            }
        }
        Ok(())
    }

    /// Cancels the protection orders of the position, except the stages `protection` keeps as
    /// they are. Returns every trail that rested, with the percent it closes and its extreme (None:
    /// not active), and the numbers of the stages kept.
    fn take_down_protection(
        &self,
        position: &Position,
        protection: &Protection,
        ts: i64,
    ) -> Result<(Vec<Rested>, Vec<u32>), EngineError> {
        let mut rested: Vec<Rested> = Vec::new();
        let mut kept: Vec<u32> = Vec::new();
        for mut order in self.store.list_open_orders(&position.account_id)? {
            if order.symbol != position.symbol || !order.close_position {
                continue;
            }
            if order.order_type == OrderType::TrailingStopMarket {
                let stage = stage_of(&order)?;
                if let Some(stage) = &stage {
                    let wanted = protection
                        .trailing_stages
                        .iter()
                        .find(|w| w.stage == stage.stage && w.size_pct == stage.size_pct);
                    if let Some(wanted) = wanted {
                        if same_trailing(&stage.spec, &wanted.spec)? {
                            kept.push(stage.stage);
                            continue;
                        }
                    }
                }
                rested.push((
                    trailing_spec_of(&order)?,
                    stage.map_or(100, |s| s.size_pct),
                    order.trailing_extreme.clone(),
                ));
            }
            self.close_order(&mut order, None, ts)?;
        }
        Ok((rested, kept))
    }

    /// What a stage of `size_pct` closes of the position as it is now.
    fn stage_part(&self, position: &Position, size_pct: u32) -> Result<Dec, EngineError> {
        let market = self.require_account(&position.account_id)?.market();
        let step = dec(&self.instrument(&market, &position.symbol)?.quantity_step)?;
        staged::stage_quantity(&dec(&position.quantity)?, size_pct, &step)
            .map_err(|e| math_error("the stage size", e))
    }

    /// The stages the owner asks for on an open position, with every start as a price and the
    /// numbers of the unchanged ones kept. A break-even that the price has already passed is a
    /// start at once. A stage too small to place is refused here, where the owner can be told,
    /// rather than left out.
    pub fn stages_by_hand(
        &self,
        account_id: &str,
        symbol: &str,
        plans: &[StagePlan],
    ) -> Result<Vec<TrailingStage>, EngineError> {
        if plans.is_empty() {
            return Ok(Vec::new());
        }
        let account = self.require_account(account_id)?;
        let position = self
            .store
            .get_open_position(account_id, symbol)?
            .ok_or_else(|| EngineError::Invalid(format!("No open {symbol} position")))?;
        let current = self.protection_of(account_id, symbol)?.trailing_stages;
        let instrument = self.instrument(&account.market(), symbol)?;
        let entry = dec(&position.entry_price)?;
        let quote = (self.get_quote)(&account, symbol)
            .ok_or_else(|| EngineError::Invalid("No market data".to_string()))?;
        let last = dec(&quote.last)?;
        let tick = dec(&instrument.price_tick)?;
        let failed = |e| math_error("the trailing stages", e);
        if let Some(refused) =
            staged::callback_refusal(position.side, &last, plans, &current, &tick)
                .map_err(failed)?
        {
            return Err(EngineError::Invalid(refused));
        }
        let mut stages = resolve_stages(
            position.side,
            &entry,
            plans,
            &account.config,
            &instrument.price_tick,
        )?;
        for (stage, plan) in stages.iter_mut().zip(plans) {
            let Some(start) = &stage.spec.activation_price else {
                continue;
            };
            // A short's break-even is below its entry by the whole spread, which may be the wider.
            if !dec(start)?.gt(&zero()) {
                return Err(EngineError::Invalid(format!(
                    "stage {} can never start: its price would be {start}",
                    stage.stage
                )));
            }
            let ahead = match position.side {
                PositionSide::Long => dec(start)?.gt(&last),
                PositionSide::Short => dec(start)?.lt(&last),
            };
            // A stage in force with this very start is the one asked for again: keeping its price
            // lets it be matched and left alone, best price and all.
            let in_force = current
                .iter()
                .any(|c| c.size_pct == stage.size_pct && c.spec == stage.spec);
            if plan.start == StageStart::Breakeven && !ahead && !in_force {
                stage.spec.activation_price = None;
            }
        }
        let stages = staged::number_stages(&current, stages).map_err(failed)?;
        let min = dec(&instrument.min_quantity)?;
        for stage in stages.iter().filter(|s| s.size_pct < 100) {
            // One left as it was keeps the size it was made with.
            if !current.contains(stage) && self.stage_part(&position, stage.size_pct)?.lt(&min) {
                return Err(EngineError::Invalid(format!(
                    "A trailing stop of {}% is below the minimum size of this position",
                    stage.size_pct
                )));
            }
        }
        Ok(stages)
    }

    /// Flat positions cannot be reduced: clears every reduce-only order on the symbol.
    pub(super) fn cancel_protection(
        &self,
        account_id: &str,
        symbol: &str,
        except_order_id: Option<&str>,
        ts: i64,
    ) -> Result<(), EngineError> {
        for mut order in self.store.list_open_orders(account_id)? {
            if order.symbol == symbol
                && order.reduce_only
                && Some(order.id.as_str()) != except_order_id
            {
                self.close_order(&mut order, Some("Position closed"), ts)?;
            }
        }
        Ok(())
    }

    /// Cancels an order and releases its reservation. CANCELED is the only way TS closes one.
    pub(super) fn close_order(
        &self,
        order: &mut Order,
        reason: Option<&str>,
        ts: i64,
    ) -> Result<(), EngineError> {
        order.status = OrderStatus::Canceled;
        order.reserved_margin = "0".to_string();
        order.reject_reason = reason.map(str::to_string);
        order.updated_at = ts;
        self.store.save_order(order)?;
        Ok(())
    }
}
