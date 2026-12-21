//! Replacing and cancelling protection orders, and closing orders.

use mochi_decimal::Dec;
use mochi_domain::{
    EntryOrderType, Order, OrderRequest, OrderStatus, OrderType, Position, Protection,
    TrailingStage, TrailingStopSpec,
};

use super::engine::PaperExecutionEngine;
use super::store::PaperStore;
use super::types::{
    closing_side, dec, given, math_error, same_trailing, stage_of, trailing_spec_of, EngineError,
    EngineEvent,
};

/// `size_pct` of the position, rounded down to a size that can be ordered.
fn stage_quantity(position: &Position, size_pct: u32, step: &str) -> Result<Dec, EngineError> {
    let step = dec(step)?;
    dec(&position.quantity)?
        .mul(&dec(&size_pct.to_string())?)
        .div(&dec("100")?)
        .and_then(|part| part.floor_to_step(&step))
        .map_err(|e| math_error("the stage size", e))
}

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
        // Every trail that rested, with the percent it closes and its extreme (None: not active).
        let mut rested: Vec<(TrailingStopSpec, u32, Option<String>)> = Vec::new();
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
                    let part = stage_quantity(position, stage.size_pct, &instrument.quantity_step)?;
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
