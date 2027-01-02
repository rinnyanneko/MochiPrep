//! What a position made, once a sync finds it gone: read for the alert that says it closed. The
//! exchanges tell it in three ways: one record for the whole position (OKX), one row for each
//! closing order (Bybit), or only what each fill realized (Binance).
//!
//! An answer is used only when it certainly is this position's and all of it. Anything else is
//! `None`, which the caller may ask again: an exchange can write its record a little after the
//! position is gone.

use mochi_decimal::Dec;
use mochi_domain::{ExchangePositionRecord, InstrumentSpecification, PositionSide};

use super::history::{record_of, venue_time};
use super::protection::{effect_on, FillEffect};
use super::{dec, zero, EngineError, ExchangeEngine, OpenPositionResult, Registry};
use crate::venue::{nullish, strict, VenueFill};

/// A closing order or fill counts only when it is this much later than the position's last change.
/// The part closed by that change could be stamped a little after it, and would pass for the rest
/// of the position while the exchange has not listed the last close yet.
const AFTER_LAST_CHANGE_MS: i64 = 1_000;

/// A position the last good sync saw and the newest one does not.
#[derive(Debug, Clone)]
pub struct GonePosition {
    side: PositionSide,
    /// In base units, as last seen.
    quantity: String,
    was: OpenPositionResult,
}

impl GonePosition {
    /// `None` when the exchange gave nothing to tell this position's close from another's by.
    pub fn new(side: PositionSide, quantity: String, was: OpenPositionResult) -> Option<Self> {
        let known = (!was.pos_id.is_empty() && was.opened_at.is_some()) || was.updated_at.is_some();
        known.then_some(GonePosition {
            side,
            quantity,
            was,
        })
    }

    fn is_since_last_change(&self, at: Option<i64>) -> bool {
        at.zip(self.was.updated_at)
            .is_some_and(|(at, changed)| at > changed.saturating_add(AFTER_LAST_CHANGE_MS))
    }

    /// Whether anything was added to it since it was last seen, or more was closed than it held.
    fn grew(&self, fills: &[VenueFill], spec: &InstrumentSpecification) -> bool {
        let that = |effect: FillEffect| {
            fills.iter().filter(move |fill| {
                effect_on(fill, self.side) == Some(effect)
                    && self.is_since_last_change(venue_time(&fill.fill_ms))
            })
        };
        that(FillEffect::Added).next().is_some()
            || self
                .beside_held(
                    that(FillEffect::Reduced).map(|fill| nullish(&fill.fill_size)),
                    spec,
                )
                .is_some_and(|(closed, held)| closed.gt(&held))
    }

    /// Whether `sizes`, in contracts, are together exactly what the position held.
    fn is_all_of<'a>(
        &self,
        sizes: impl Iterator<Item = Option<&'a str>>,
        spec: &InstrumentSpecification,
    ) -> bool {
        self.beside_held(sizes, spec)
            .is_some_and(|(closed, held)| closed.eq_value(&held))
    }

    /// `sizes`, in contracts, together, and what the position held, both in base units.
    fn beside_held<'a>(
        &self,
        sizes: impl Iterator<Item = Option<&'a str>>,
        spec: &InstrumentSpecification,
    ) -> Option<(Dec, Dec)> {
        let closed = dec(&total(sizes)?).ok()?;
        let contract_value = dec(&spec.venue_contract_value).ok()?;
        Some((closed.mul(&contract_value), dec(&self.quantity).ok()?))
    }
}

/// How a position ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseKind {
    Ordinary,
    Liquidated,
    AutoDeleveraged,
}

/// What a closed position made. `None` is what the exchange did not report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionClose {
    pub pnl: String,
    /// Whether fees are taken off `pnl`. When not, `fees_paid` is only what closing cost.
    pub after_fees: bool,
    pub exit_price: Option<String>,
    /// Positive = paid.
    pub fees_paid: Option<String>,
    /// Positive = paid.
    pub funding_paid: Option<String>,
    /// The most the position held, in base units, where `pnl` covers all of it and so the parts
    /// closed earlier too.
    pub max_quantity: Option<String>,
    pub held_ms: Option<i64>,
    pub kind: CloseKind,
}

impl ExchangeEngine {
    /// How each of `gone` closed. Only reads, and takes no part in the order queue, so it never
    /// holds up an order, an exit or a sync. A retired session is not read: its plugin would open
    /// a new one with the owner's key.
    pub async fn closes(
        &self,
        gone: &[GonePosition],
    ) -> Result<Vec<Option<PositionClose>>, EngineError> {
        let venue = self.deps.venue.as_ref();
        let registry = self.rows(|rows| Ok(Registry(rows.instruments()))).await?;
        self.check_dispatch()?;
        let (mut whole, mut orders) = (Vec::new(), Vec::new());
        for row in &venue.positions_history(None).await? {
            let Ok(record) = record_of(venue, row, "") else {
                continue;
            };
            // Only the record of a whole position has the direction it was opened in.
            if strict(&row.direction).is_some() {
                whole.push(record);
            } else {
                orders.push(record);
            }
        }
        let mut closes = Vec::with_capacity(gone.len());
        for position in gone {
            let symbol = &position.was.symbol;
            let Ok(spec) = registry.get(symbol) else {
                closes.push(None);
                continue;
            };
            let inst_id = venue.instrument_id(symbol);
            let close = if let Some(close) = from_whole(&whole, &inst_id, position, spec) {
                Some(close)
            } else if let Some(close) = from_orders(&orders, &inst_id, position, spec) {
                // The orders cannot show that the position grew first, and so that one of them
                // may be missing. The fills can.
                let fills = self.fills_of(symbol).await?;
                (!position.grew(&fills, spec)).then_some(close)
            } else if whole.is_empty() && orders.is_empty() {
                from_fills(&self.fills_of(symbol).await?, position, spec)
            } else {
                None
            };
            closes.push(close);
        }
        Ok(closes)
    }

    /// The pair's recent fills, for [`Self::closes`].
    async fn fills_of(&self, symbol: &str) -> Result<Vec<VenueFill>, EngineError> {
        self.check_dispatch()?;
        let venue = self.deps.venue.as_ref();
        let inst_id = venue.instrument_id(symbol);
        let mut fills = venue.recent_fills(symbol).await?;
        fills.retain(|fill| {
            nullish(&fill.symbol).is_some_and(|id| venue.instrument_id(id) == inst_id)
        });
        Ok(fills)
    }
}

/// The record of the position itself. One that says it was closed in part is not the end of it.
fn from_whole(
    records: &[ExchangePositionRecord],
    inst_id: &str,
    position: &GonePosition,
    spec: &InstrumentSpecification,
) -> Option<PositionClose> {
    let record = records.iter().find(|record| {
        record.inst_id == inst_id
            && record.pos_id == position.was.pos_id
            && Some(record.opened_at) == position.was.opened_at
            && matches!(record.close_type.as_str(), "2" | "3" | "6")
    })?;
    let contract_value = dec(&spec.venue_contract_value).ok()?;
    let held = dec(&position.quantity).ok()?;
    let most = record.size.as_deref().and_then(|size| dec(size).ok());
    Some(PositionClose {
        pnl: record.realized_pnl.clone(),
        after_fees: true,
        exit_price: record.exit_price.clone(),
        fees_paid: record.fees_paid.clone(),
        funding_paid: record.funding_paid.clone(),
        max_quantity: most
            .map(|most| most.mul(&contract_value))
            .filter(|most| most.gt(&held))
            .map(|most| most.to_fixed()),
        held_ms: Some(record.closed_at - record.opened_at).filter(|held| *held >= 0),
        kind: kind_of(&record.close_type),
    })
}

/// The orders that closed the position: every one since it last changed, and together exactly what
/// it held.
fn from_orders(
    rows: &[ExchangePositionRecord],
    inst_id: &str,
    position: &GonePosition,
    spec: &InstrumentSpecification,
) -> Option<PositionClose> {
    let rows: Vec<_> = rows
        .iter()
        .filter(|row| {
            row.inst_id == inst_id
                && row.side == Some(position.side)
                && position.is_since_last_change(Some(row.closed_at))
        })
        .collect();
    if !position.is_all_of(rows.iter().map(|row| row.size.as_deref()), spec) {
        return None;
    }
    Some(PositionClose {
        pnl: total(rows.iter().map(|row| Some(row.realized_pnl.as_str())))?,
        after_fees: true,
        exit_price: average(
            rows.iter()
                .map(|row| Some((row.exit_price.as_deref()?, row.size.as_deref()?))),
            spec,
        ),
        fees_paid: total(rows.iter().map(|row| row.fees_paid.as_deref())),
        funding_paid: total(rows.iter().map(|row| row.funding_paid.as_deref())),
        max_quantity: None,
        held_ms: None,
        kind: rows
            .first()
            .map_or(CloseKind::Ordinary, |row| kind_of(&row.close_type)),
    })
}

/// The fills since the position last changed, together exactly what it held. One on the other side
/// means the pair was traded again, and then nothing says which fills were this position's.
fn from_fills(
    fills: &[VenueFill],
    position: &GonePosition,
    spec: &InstrumentSpecification,
) -> Option<PositionClose> {
    let closing = match position.side {
        PositionSide::Long => "sell",
        PositionSide::Short => "buy",
    };
    let fills: Vec<_> = fills
        .iter()
        .filter(|fill| position.is_since_last_change(venue_time(&fill.fill_ms)))
        .collect();
    if fills.iter().any(|fill| strict(&fill.side) != Some(closing))
        || !position.is_all_of(fills.iter().map(|fill| nullish(&fill.fill_size)), spec)
    {
        return None;
    }
    Some(PositionClose {
        pnl: total(fills.iter().map(|fill| nullish(&fill.realized_pnl)))?,
        after_fees: false,
        exit_price: average(
            fills
                .iter()
                .map(|fill| Some((nullish(&fill.price)?, nullish(&fill.fill_size)?))),
            spec,
        ),
        fees_paid: total(fills.iter().map(|fill| nullish(&fill.fee))),
        funding_paid: None,
        max_quantity: None,
        held_ms: None,
        kind: CloseKind::Ordinary,
    })
}

/// `close_type` as docs/PLUGIN_PROTOCOL.md lists the codes.
fn kind_of(close_type: &str) -> CloseKind {
    match close_type {
        "3" => CloseKind::Liquidated,
        "5" | "6" => CloseKind::AutoDeleveraged,
        _ => CloseKind::Ordinary,
    }
}

/// `None` when there is nothing to add, or any part is missing or does not read.
fn total<'a>(mut amounts: impl Iterator<Item = Option<&'a str>>) -> Option<String> {
    let first = dec(amounts.next()??).ok()?;
    amounts
        .try_fold(first, |sum, amount| Some(sum.add(&dec(amount?).ok()?)))
        .map(|sum| sum.to_fixed())
}

/// The average of `(price, size)` by size, to the pair's tick.
fn average<'a>(
    parts: impl Iterator<Item = Option<(&'a str, &'a str)>>,
    spec: &InstrumentSpecification,
) -> Option<String> {
    let parts: Vec<_> = parts
        .map(|part| {
            let (price, size) = part?;
            Some((dec(price).ok()?, dec(size).ok()?))
        })
        .collect::<Option<_>>()?;
    let (first, _) = parts.first()?;
    if parts.iter().all(|(price, _)| price.eq_value(first)) {
        return Some(first.to_fixed());
    }
    let (value, size) = parts
        .iter()
        .fold((zero(), zero()), |(value, held), (price, size)| {
            (value.add(&price.mul(size)), held.add(size))
        });
    let average = value.div(&size).ok()?;
    let tick = dec(&spec.price_tick).ok()?;
    Some(average.round_to_step(&tick).ok()?.to_fixed())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venue::VenueField;

    const OPENED: i64 = 1_000_000;
    const CHANGED: i64 = 2_000_000;

    fn spec() -> InstrumentSpecification {
        let specs = mochi_domain::default_instruments();
        let mut spec = specs.into_iter().find(|s| s.symbol == "BTCUSDT").unwrap();
        spec.venue_contract_value = "0.01".into();
        spec.price_tick = "0.1".into();
        spec
    }

    /// 0.03 BTC, three contracts, opened at `OPENED` and last changed at `CHANGED`.
    fn gone(side: PositionSide) -> GonePosition {
        let was = OpenPositionResult {
            symbol: "BTCUSDT".into(),
            pos_id: "p1".into(),
            opened_at: Some(OPENED),
            updated_at: Some(CHANGED),
            opening_side: None,
            realized_pnl: None,
            unrealized_pnl: None,
        };
        GonePosition::new(side, "0.03".into(), was).unwrap()
    }

    fn record(size: &str, pnl: &str, exit: &str, closed_at: i64) -> ExchangePositionRecord {
        ExchangePositionRecord {
            account_id: String::new(),
            pos_id: "p1".into(),
            opened_at: OPENED,
            inst_id: "BTC".into(),
            closed_at,
            realized_pnl: pnl.into(),
            close_type: "2".into(),
            opening_side: None,
            symbol: None,
            side: Some(PositionSide::Long),
            size: Some(size.into()),
            entry_price: None,
            exit_price: Some(exit.into()),
            gross_pnl: None,
            fees_paid: Some("0.1".into()),
            funding_paid: None,
        }
    }

    fn fill(side: &str, size: &str, pnl: &str, price: &str, at: i64) -> VenueFill {
        let text = |value: &str| Some(VenueField::Text(value.into()));
        VenueFill {
            side: text(side),
            fill_size: text(size),
            realized_pnl: text(pnl),
            price: text(price),
            fee: text("0.02"),
            fill_ms: text(&at.to_string()),
            ..VenueFill::default()
        }
    }

    const LATER: i64 = CHANGED + 60_000;

    #[test]
    fn a_position_with_nothing_to_find_it_by_is_not_looked_for() {
        let mut was = gone(PositionSide::Long).was;
        was.updated_at = None;
        assert!(GonePosition::new(PositionSide::Long, "1".into(), was.clone()).is_some());
        was.opened_at = None;
        assert!(GonePosition::new(PositionSide::Long, "1".into(), was).is_none());
    }

    #[test]
    fn a_whole_record_is_taken_only_for_its_own_finished_position() {
        let find = |edit: fn(&mut ExchangePositionRecord)| {
            let mut row = record("5", "-3", "60500", LATER);
            edit(&mut row);
            from_whole(&[row], "BTC", &gone(PositionSide::Long), &spec())
        };
        let close = find(|_| {}).unwrap();
        assert_eq!((close.pnl.as_str(), close.after_fees), ("-3", true));
        assert_eq!(close.held_ms, Some(LATER - OPENED));
        // It held five contracts at most, and three at the end.
        assert_eq!(close.max_quantity.as_deref(), Some("0.05"));
        assert_eq!(
            find(|r| r.size = Some("3".into())).unwrap().max_quantity,
            None
        );
        for (code, kind) in [
            ("3", CloseKind::Liquidated),
            ("6", CloseKind::AutoDeleveraged),
        ] {
            let mut row = record("3", "1", "1", LATER);
            row.close_type = code.into();
            let close = from_whole(&[row], "BTC", &gone(PositionSide::Long), &spec());
            assert_eq!(close.unwrap().kind, kind);
        }
        // Closed, liquidated or deleveraged in part, another position, another pair.
        assert_eq!(find(|r| r.close_type = "1".into()), None);
        assert_eq!(find(|r| r.close_type = "4".into()), None);
        assert_eq!(find(|r| r.close_type = "5".into()), None);
        assert_eq!(find(|r| r.opened_at += 1), None);
        assert_eq!(find(|r| r.pos_id = "p2".into()), None);
        assert_eq!(find(|r| r.inst_id = "ETH".into()), None);
    }

    #[test]
    fn closing_orders_are_added_up_when_they_are_all_of_the_position() {
        let find = |rows: &[ExchangePositionRecord]| {
            from_orders(rows, "BTC", &gone(PositionSide::Long), &spec())
        };
        let close = find(&[
            record("1", "2.5", "60001", LATER + 5),
            record("2", "-1", "60000", LATER),
        ])
        .unwrap();
        assert_eq!((close.pnl.as_str(), close.after_fees), ("1.5", true));
        assert_eq!(close.fees_paid.as_deref(), Some("0.2"));
        // 60000.33… to the pair's tick.
        assert_eq!(close.exit_price.as_deref(), Some("60000.3"));
        assert_eq!((close.held_ms, close.max_quantity), (None, None));

        // One order is not listed yet, or there is more than the position held.
        assert_eq!(find(&[]), None);
        assert_eq!(find(&[record("2", "1", "1", LATER)]), None);
        assert_eq!(find(&[record("4", "1", "1", LATER)]), None);
        // The other side, another pair, and no size to tell by.
        let mut short = record("3", "1", "1", LATER);
        short.side = Some(PositionSide::Short);
        let mut other = record("3", "1", "1", LATER);
        other.inst_id = "ETH".into();
        let mut unsized_row = record("3", "1", "1", LATER);
        unsized_row.size = None;
        assert_eq!(find(&[short]), None);
        assert_eq!(find(&[other]), None);
        assert_eq!(find(&[unsized_row]), None);
    }

    /// Half was closed, the position showed the rest, and then the rest closed. Before its row is
    /// listed, the first half's, stamped a moment after the position changed, is the same size.
    #[test]
    fn an_earlier_part_never_passes_for_the_rest() {
        let part = record("3", "99", "61000", CHANGED + 40);
        let find = |rows: &[ExchangePositionRecord]| {
            from_orders(rows, "BTC", &gone(PositionSide::Long), &spec())
        };
        assert_eq!(find(std::slice::from_ref(&part)), None);
        let rest = record("3", "-4", "60000", LATER);
        assert_eq!(find(&[rest, part]).unwrap().pnl, "-4");

        let part = fill("sell", "3", "99", "61000", CHANGED + 40);
        let find = |fills: &[VenueFill]| from_fills(fills, &gone(PositionSide::Long), &spec());
        assert_eq!(find(std::slice::from_ref(&part)), None);
        let rest = fill("sell", "3", "-4", "60000", LATER);
        assert_eq!(find(&[rest, part]).unwrap().pnl, "-4");
    }

    /// One was added and two closed before the next sync. With only the first close listed, its
    /// size is all the position was last seen to hold.
    #[test]
    fn a_position_that_grew_since_is_noticed() {
        let typed = |sub_type: &str, at: i64| VenueFill {
            sub_type: Some(VenueField::Text(sub_type.into())),
            ..fill("buy", "1", "0", "60000", at)
        };
        let (long, short) = (gone(PositionSide::Long), gone(PositionSide::Short));
        assert!(long.grew(&[typed("5", LATER + 1), typed("3", LATER)], &spec()));
        assert!(short.grew(&[typed("4", LATER)], &spec()));
        // Typed only as bought or sold.
        assert!(long.grew(&[typed("1", LATER)], &spec()));
        assert!(!long.grew(&[typed("2", LATER)], &spec()));
        assert!(short.grew(&[typed("2", LATER)], &spec()));
        // What opened it, what closed it, and the other side opened after it.
        assert!(!long.grew(
            &[typed("4", LATER), typed("5", LATER), typed("3", CHANGED)],
            &spec()
        ));
        assert!(!short.grew(&[typed("3", LATER), typed("6", LATER)], &spec()));
        // Added within the moment left to its last change, but it closed more than it held.
        let closes = [1, 2, 3, 4].map(|n| typed("5", LATER + n));
        assert!(!long.grew(&closes[..3], &spec()));
        assert!(long.grew(&closes, &spec()));
        assert!(!short.grew(&closes, &spec()));
    }

    #[test]
    fn closing_fills_are_added_up_before_fees() {
        let short = gone(PositionSide::Short);
        let find = |fills: &[VenueFill]| from_fills(fills, &short, &spec());
        let fills = [
            fill("buy", "1", "2", "60000", LATER),
            fill("buy", "2", "0.5", "60000", LATER),
        ];
        let close = find(&fills).unwrap();
        assert_eq!((close.pnl.as_str(), close.after_fees), ("2.5", false));
        assert_eq!(close.fees_paid.as_deref(), Some("0.04"));
        assert_eq!(close.exit_price.as_deref(), Some("60000"));

        // A fee charged in another coin leaves the total unknown, not short.
        let mut unpriced = fills.clone();
        unpriced[0].fee = None;
        assert_eq!(find(&unpriced).unwrap().fees_paid, None);
        // An older plugin says nothing of the side or the result.
        let mut old = fills.clone();
        old[0].side = None;
        assert_eq!(find(&old), None);
        let mut old = fills.clone();
        old[0].realized_pnl = None;
        assert_eq!(find(&old), None);
        // The pair was opened again since.
        let again = fill("sell", "1", "0", "60000", LATER + 1);
        assert_eq!(find(&[again, fills[0].clone(), fills[1].clone()]), None);
        assert_eq!(find(&fills[..1]), None);
    }
}
