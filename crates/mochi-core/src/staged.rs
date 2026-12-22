//! Staged trailing stops: the prices derived from the stages asked for, and which stages an agent
//! may ask for. The risk engine and the execution engines all work them out here, so they cannot
//! disagree about where a stage starts or where the fixed stop sits.

use mochi_decimal::Dec;
use mochi_domain::{
    AiStageStart, AiTrailingStages, InstrumentSpecification, PaperAccountConfig, PositionSide,
    StagePlan, StageStart, StagedExit, TrailingKind, TrailingStage, TrailingStopSpec,
};

use crate::paper::validate_trailing;
use crate::CoreError;

/// More would split a small position into pieces below the exchange's minimum size.
pub const MAX_STAGES: usize = 5;
pub const MIN_STAGE_PCT: u32 = 10;
/// The fixed stop sits this many stage 1 callbacks from the entry: just outside stage 1, so it
/// fires only when stage 1 does not work.
const FIXED_STOP_CALLBACKS: &str = "1.1";
/// The profit after costs that stage 1 has locked in where `BREAKEVEN` starts, in stage 1
/// callbacks.
const SMALL_PROFIT_CALLBACKS: &str = "0.1";

/// What entering and leaving costs per unit: the taker fee and the slippage, both ways.
pub fn round_trip_cost(entry: &Dec, fees: &PaperAccountConfig) -> Result<Dec, CoreError> {
    let two = Dec::parse("2")?;
    let slippage = Dec::parse(&fees.slippage_bps)?
        .mul(&two)
        .div(&Dec::parse("10000")?)?;
    Ok(entry.mul(&Dec::parse(&fees.taker_fee_rate)?.mul(&two).add(&slippage)))
}

/// The callback as a price distance when the best price is the entry.
fn distance(entry: &Dec, plan: &StagePlan) -> Result<Dec, CoreError> {
    let callback = Dec::parse(&plan.callback)?;
    Ok(match plan.kind {
        TrailingKind::Ratio => entry.mul(&callback),
        TrailingKind::Spread => callback,
    })
}

/// The fixed stop behind stage 1, rounded away from the entry.
pub fn fixed_stop(
    side: PositionSide,
    entry: &Dec,
    first: &StagePlan,
    tick: &Dec,
) -> Result<Dec, CoreError> {
    let away = distance(entry, first)?.mul(&Dec::parse(FIXED_STOP_CALLBACKS)?);
    Ok(match side {
        PositionSide::Long => entry.sub(&away).floor_to_step(tick)?,
        PositionSide::Short => entry.add(&away).ceil_to_step(tick)?,
    })
}

/// The price at which stage 1's trigger has reached the entry plus costs plus a small profit. The
/// level is rounded to the tick before the callback is added, because the trigger itself is
/// rounded against the trader: it must not land below costs for that.
pub fn breakeven_start(
    side: PositionSide,
    entry: &Dec,
    first: &StagePlan,
    cost: &Dec,
    tick: &Dec,
) -> Result<Dec, CoreError> {
    let profit = cost.add(&distance(entry, first)?.mul(&Dec::parse(SMALL_PROFIT_CALLBACKS)?));
    let callback = Dec::parse(&first.callback)?;
    let one = Dec::parse("1")?;
    Ok(match side {
        PositionSide::Long => {
            let level = entry.add(&profit).ceil_to_step(tick)?;
            match first.kind {
                TrailingKind::Ratio => level.div(&one.sub(&callback))?,
                TrailingKind::Spread => level.add(&callback),
            }
            .ceil_to_step(tick)?
        }
        PositionSide::Short => {
            let level = entry.sub(&profit).floor_to_step(tick)?;
            match first.kind {
                TrailingKind::Ratio => level.div(&one.add(&callback))?,
                TrailingKind::Spread => level.sub(&callback),
            }
            .floor_to_step(tick)?
        }
    })
}

/// The stages with every start as a price, for a position entered at `entry`.
pub fn resolve(
    side: PositionSide,
    entry: &Dec,
    plans: &[StagePlan],
    cost: &Dec,
    tick: &Dec,
) -> Result<Vec<TrailingStage>, CoreError> {
    (1..)
        .zip(plans)
        .map(|(stage, plan)| {
            let activation_price = match &plan.start {
                StageStart::AtOnce => None,
                StageStart::Breakeven => {
                    Some(breakeven_start(side, entry, &plans[0], cost, tick)?.to_fixed())
                }
                StageStart::Price(price) => Some(Dec::parse(price)?.to_fixed()),
            };
            Ok(TrailingStage {
                stage,
                spec: TrailingStopSpec {
                    kind: plan.kind,
                    callback: plan.callback.clone(),
                    activation_price,
                },
                size_pct: plan.size_pct,
            })
        })
        .collect()
}

/// Why a callback is outside the trailing limits, or None. Asked before any price is worked out: a
/// ratio of 1 has no trigger price, and the break-even price would divide by zero. `reference` is
/// [`validate_trailing`]'s. A callback one of the stages `in_force` has was judged when that was
/// made, and is not again.
pub fn callback_refusal(
    side: PositionSide,
    reference: &Dec,
    plans: &[StagePlan],
    in_force: &[TrailingStage],
    tick: &Dec,
) -> Result<Option<String>, CoreError> {
    for (stage, plan) in (1..).zip(plans) {
        let callback = Dec::parse(&plan.callback)?;
        let mut judged = false;
        for was in in_force {
            judged |= was.size_pct == plan.size_pct
                && was.spec.kind == plan.kind
                && Dec::parse(&was.spec.callback)?.eq_value(&callback);
        }
        if judged {
            continue;
        }
        let spec = TrailingStopSpec {
            kind: plan.kind,
            callback: plan.callback.clone(),
            activation_price: None,
        };
        if let Some(refused) = validate_trailing(side, reference, &spec, tick)? {
            return Ok(Some(format!("stage {stage}: {refused}")));
        }
    }
    Ok(None)
}

/// Why a stage can never start, or None: a short's break-even is below its entry by the whole
/// spread, which may be the wider.
pub fn never_starts(stages: &[TrailingStage]) -> Result<Option<String>, CoreError> {
    for stage in stages {
        if let Some(start) = &stage.spec.activation_price {
            let price = Dec::parse(start)?;
            if price.is_zero() || price.is_negative() {
                return Ok(Some(format!(
                    "stage {} can never start: its price would be {start}",
                    stage.stage
                )));
            }
        }
    }
    Ok(None)
}

/// `size_pct` of `quantity`, rounded down to a size that can be ordered.
pub fn stage_quantity(quantity: &Dec, size_pct: u32, step: &Dec) -> Result<Dec, CoreError> {
    Ok(quantity
        .mul(&Dec::parse(&size_pct.to_string())?)
        .div(&Dec::parse("100")?)?
        .floor_to_step(step)?)
}

/// Gives wanted stages their numbers: one that is in force unchanged keeps its own, so its order is
/// left alone, and the others take the free numbers in order. The numbers in `wanted` are ignored.
pub fn number_stages(
    current: &[TrailingStage],
    wanted: Vec<TrailingStage>,
) -> Result<Vec<TrailingStage>, CoreError> {
    let mut free: Vec<u32> = (1..=current.len() as u32 + wanted.len() as u32 + MAX_STAGES as u32)
        .rev()
        .collect();
    let mut kept = vec![None; wanted.len()];
    for (stage, kept) in wanted.iter().zip(&mut kept) {
        for was in current {
            if free.contains(&was.stage)
                && was.size_pct == stage.size_pct
                && same_spec(&was.spec, &stage.spec)?
            {
                free.retain(|n| *n != was.stage);
                *kept = Some(was.stage);
                break;
            }
        }
    }
    let mut stages: Vec<TrailingStage> = wanted
        .into_iter()
        .zip(kept)
        .map(|(stage, kept)| TrailingStage {
            stage: kept.or_else(|| free.pop()).unwrap_or(stage.stage),
            ..stage
        })
        .collect();
    stages.sort_by_key(|s| s.stage);
    Ok(stages)
}

/// The position the owner sets stages on.
pub struct ByHand<'a> {
    pub side: PositionSide,
    pub entry: &'a Dec,
    pub last: &'a Dec,
    pub quantity: &'a Dec,
    /// The stages in force.
    pub current: &'a [TrailingStage],
    pub fees: &'a PaperAccountConfig,
    pub instrument: &'a InstrumentSpecification,
}

/// The stages the owner asks for on an open position, with every start as a price and the numbers
/// of the unchanged ones kept, or why they are refused. A break-even that the price has already
/// passed is a start at once. A stage too small to place is refused here, where the owner can be
/// told, rather than left out.
pub fn by_hand(
    on: &ByHand<'_>,
    plans: &[StagePlan],
) -> Result<Result<Vec<TrailingStage>, String>, CoreError> {
    if plans.is_empty() {
        return Ok(Ok(Vec::new()));
    }
    let tick = Dec::parse(&on.instrument.price_tick)?;
    if let Some(refused) = callback_refusal(on.side, on.last, plans, on.current, &tick)? {
        return Ok(Err(refused));
    }
    let cost = round_trip_cost(on.entry, on.fees)?;
    let mut stages = resolve(on.side, on.entry, plans, &cost, &tick)?;
    if let Some(refused) = never_starts(&stages)? {
        return Ok(Err(refused));
    }
    for (stage, plan) in stages.iter_mut().zip(plans) {
        let Some(start) = &stage.spec.activation_price else {
            continue;
        };
        let price = Dec::parse(start)?;
        let ahead = match on.side {
            PositionSide::Long => price.gt(on.last),
            PositionSide::Short => price.lt(on.last),
        };
        // A stage in force with this very start is the one asked for again: keeping its price
        // lets it be matched and left alone, best price and all.
        let in_force = on
            .current
            .iter()
            .any(|c| c.size_pct == stage.size_pct && c.spec == stage.spec);
        if plan.start == StageStart::Breakeven && !ahead && !in_force {
            stage.spec.activation_price = None;
        }
    }
    let stages = number_stages(on.current, stages)?;
    let step = Dec::parse(&on.instrument.quantity_step)?;
    let min = Dec::parse(&on.instrument.min_quantity)?;
    for stage in stages.iter().filter(|s| s.size_pct < 100) {
        // One left as it was keeps the size it was made with.
        if !on.current.contains(stage)
            && stage_quantity(on.quantity, stage.size_pct, &step)?.lt(&min)
        {
            return Ok(Err(format!(
                "A trailing stop of {}% is below the minimum size of this position",
                stage.size_pct
            )));
        }
    }
    Ok(Ok(stages))
}

/// Same kind, callback and activation, compared as numbers so `0.01` equals `0.010`.
fn same_spec(a: &TrailingStopSpec, b: &TrailingStopSpec) -> Result<bool, CoreError> {
    if a.kind != b.kind || !Dec::parse(&a.callback)?.eq_value(&Dec::parse(&b.callback)?) {
        return Ok(false);
    }
    Ok(match (&a.activation_price, &b.activation_price) {
        (None, None) => true,
        (Some(x), Some(y)) => Dec::parse(x)?.eq_value(&Dec::parse(y)?),
        _ => false,
    })
}

/// What no staged trailing stop may be, whoever asks for it.
pub fn shape_refusal(sizes: impl ExactSizeIterator<Item = u32>) -> Option<String> {
    if sizes.len() > MAX_STAGES {
        return Some(format!("at most {MAX_STAGES} trailing stages"));
    }
    (1..).zip(sizes).find_map(|(stage, size)| {
        (!(MIN_STAGE_PCT..=100).contains(&size))
            .then(|| format!("stage {stage} size must be {MIN_STAGE_PCT}% to 100%"))
    })
}

/// Why an agent's stages are refused, or None. The owner's own stages are held only to
/// [`shape_refusal`] and the trailing limits.
pub fn agent_refusal(
    side: PositionSide,
    entry: &Dec,
    plans: &[StagePlan],
    exit: &StagedExit,
    cost: &Dec,
    tick: &Dec,
) -> Result<Option<String>, CoreError> {
    let (asked, count) = (plans.len(), exit.count as usize);
    if exit.exact && asked != count {
        return Ok(Some(format!("needs exactly {count} stages, got {asked}")));
    }
    if asked == 0 || asked > count {
        return Ok(Some(format!("needs 1 to {count} stages, got {asked}")));
    }
    if let Some(refused) = shape_refusal(plans.iter().map(|p| p.size_pct)) {
        return Ok(Some(refused));
    }
    if plans[0].size_pct != 100 || plans[0].start != StageStart::AtOnce {
        return Ok(Some(
            "stage 1 must be 100% and start at once: it stands in for the stop loss".into(),
        ));
    }
    if let Some(i) = (1..asked - 1).find(|i| plans[*i].size_pct == 100) {
        return Ok(Some(format!(
            "stage {} closes everything, so it must be the last",
            i + 1
        )));
    }
    if let Some(refused) = callback_refusal(side, entry, plans, &[], tick)? {
        return Ok(Some(refused));
    }
    let stages = resolve(side, entry, plans, cost, tick)?;
    let breakeven = breakeven_start(side, entry, &plans[0], cost, tick)?;
    let beyond = |price: &Dec, other: &Dec| match side {
        PositionSide::Long => price.gt(other),
        PositionSide::Short => price.lt(other),
    };
    let mut previous: Option<Dec> = None;
    for (i, stage) in stages.iter().enumerate() {
        let n = stage.stage;
        if let Some(refused) = validate_trailing(side, entry, &stage.spec, tick)? {
            return Ok(Some(format!("stage {n}: {refused}")));
        }
        if i == 0 {
            continue;
        }
        if plans[i].kind != plans[0].kind {
            return Ok(Some("all stages must use the same kind of callback".into()));
        }
        if !Dec::parse(&plans[i].callback)?.lt(&Dec::parse(&plans[i - 1].callback)?) {
            return Ok(Some(format!(
                "stage {n} callback must be smaller than stage {}",
                n - 1
            )));
        }
        let Some(start) = &stage.spec.activation_price else {
            return Ok(Some(format!(
                "stage {n} needs a start: BREAKEVEN or a price"
            )));
        };
        let start = Dec::parse(start)?;
        if beyond(&breakeven, &start) {
            return Ok(Some(format!(
                "stage {n} starts at {} before stage 1 has locked in a profit at {}",
                start.to_fixed(),
                breakeven.to_fixed()
            )));
        }
        if previous.as_ref().is_some_and(|p| !beyond(&start, p)) {
            return Ok(Some(format!(
                "stage {n} must start further into profit than stage {}",
                n - 1
            )));
        }
        previous = Some(start);
    }
    Ok(None)
}

/// The model's stages with their numbers as decimal strings.
pub fn plans_of(ai: &AiTrailingStages) -> Vec<StagePlan> {
    let text = |x: f64| Dec::from_js_number(x).to_fixed();
    ai.stages
        .iter()
        .map(|stage| StagePlan {
            kind: ai.kind,
            callback: text(stage.callback),
            size_pct: stage.size_pct,
            start: match stage.start {
                AiStageStart::AtOnce => StageStart::AtOnce,
                AiStageStart::Breakeven => StageStart::Breakeven,
                AiStageStart::Price(price) => StageStart::Price(text(price)),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paper::trailing_trigger;
    use mochi_domain::{Protection, StageStart::*, TrailingKind, TrailingKind::*};
    use PositionSide::{Long, Short};

    fn d(s: &str) -> Dec {
        Dec::parse(s).unwrap()
    }
    fn plan(kind: TrailingKind, callback: &str, size_pct: u32, start: StageStart) -> StagePlan {
        StagePlan {
            kind,
            callback: callback.into(),
            size_pct,
            start,
        }
    }
    fn plans() -> Vec<StagePlan> {
        vec![
            plan(Spread, "2", 100, AtOnce),
            plan(Spread, "1.2", 50, Breakeven),
            plan(Spread, "0.5", 100, Price("105".into())),
        ]
    }
    const EXACT: StagedExit = StagedExit {
        count: 3,
        exact: true,
    };
    const UP_TO: StagedExit = StagedExit {
        count: 3,
        exact: false,
    };
    fn refusal(plans: &[StagePlan], exit: StagedExit) -> Option<String> {
        agent_refusal(Long, &d("100"), plans, &exit, &d("0.12"), &d("0.01")).unwrap()
    }

    #[test]
    fn derives_the_specs_example() {
        let (entry, cost, tick) = (d("100"), d("0.12"), d("0.01"));
        let p = plans();
        let stop = fixed_stop(Long, &entry, &p[0], &tick).unwrap();
        assert_eq!(stop.to_fixed(), "97.8");
        let starts: Vec<_> = resolve(Long, &entry, &p, &cost, &tick)
            .unwrap()
            .into_iter()
            .map(|s| (s.stage, s.size_pct, s.spec.activation_price))
            .collect();
        assert_eq!(
            starts,
            [
                (1, 100, None),
                (2, 50, Some("102.32".into())),
                (3, 100, Some("105".into()))
            ]
        );
    }

    #[test]
    fn mirrors_a_short() {
        let (entry, cost, tick) = (d("100"), d("0.12"), d("0.01"));
        let p = plans();
        let stop = fixed_stop(Short, &entry, &p[0], &tick).unwrap();
        assert_eq!(stop.to_fixed(), "102.2");
        let start = breakeven_start(Short, &entry, &p[0], &cost, &tick).unwrap();
        assert_eq!(start.to_fixed(), "97.68");
    }

    #[test]
    fn a_ratio_starts_where_the_trigger_locks_the_profit() {
        let (entry, cost, tick) = (d("100"), d("0.12"), d("0.01"));
        let first = plan(Ratio, "0.02", 100, AtOnce);
        let spec = TrailingStopSpec {
            kind: Ratio,
            callback: "0.02".into(),
            activation_price: None,
        };
        let start = breakeven_start(Long, &entry, &first, &cost, &tick).unwrap();
        let locked = trailing_trigger(Long, &spec, &start, &tick).unwrap();
        assert!(locked.gte(&d("100.32")), "{}", locked.to_fixed());
        let start = breakeven_start(Short, &entry, &first, &cost, &tick).unwrap();
        let locked = trailing_trigger(Short, &spec, &start, &tick).unwrap();
        assert!(locked.lte(&d("99.68")), "{}", locked.to_fixed());
    }

    #[test]
    fn rounds_away_from_the_entry() {
        let (entry, cost, tick) = (d("100"), d("0.12"), d("0.5"));
        let p = plans();
        let stop = fixed_stop(Long, &entry, &p[0], &tick).unwrap();
        assert_eq!(stop.to_fixed(), "97.5");
        let start = breakeven_start(Long, &entry, &p[0], &cost, &tick).unwrap();
        assert_eq!(start.to_fixed(), "102.5");
    }

    #[test]
    fn cost_is_both_taker_fees_and_slippage() {
        let fees = mochi_domain::default_account_config();
        // 2 * (0.0005 + 1 bp) of 100.
        assert_eq!(
            round_trip_cost(&d("100"), &fees).unwrap().to_fixed(),
            "0.12"
        );
    }

    #[test]
    fn refuses_what_the_rules_forbid() {
        assert_eq!(refusal(&plans(), EXACT), None);
        assert_eq!(refusal(&plans(), UP_TO), None);
        assert_eq!(refusal(&plans()[..1], UP_TO), None);

        let changed = |change: &dyn Fn(&mut Vec<StagePlan>)| {
            let mut p = plans();
            change(&mut p);
            p
        };
        let four = changed(&|p| p.push(plan(Spread, "0.2", 100, Price("107".into()))));
        for (case, stages, exit) in [
            ("two when exactly three", plans()[..2].to_vec(), EXACT),
            ("four when up to three", four, UP_TO),
            ("none", vec![], UP_TO),
            ("stage 1 at half", changed(&|p| p[0].size_pct = 50), EXACT),
            ("stage 1 later", changed(&|p| p[0].start = Breakeven), EXACT),
            (
                "equal callbacks",
                changed(&|p| p[1].callback = "2.0".into()),
                EXACT,
            ),
            ("stage 2 at once", changed(&|p| p[1].start = AtOnce), EXACT),
            (
                "a start not beyond the last",
                changed(&|p| p[2].start = Price("102.32".into())),
                EXACT,
            ),
            (
                "a start before breakeven",
                changed(&|p| p[1].start = Price("102.31".into())),
                EXACT,
            ),
            (
                "a full stage in the middle",
                changed(&|p| p[1].size_pct = 100),
                EXACT,
            ),
            ("too small a stage", changed(&|p| p[1].size_pct = 5), EXACT),
            (
                "too wide a callback",
                changed(&|p| p[0].callback = "31".into()),
                EXACT,
            ),
        ] {
            assert!(refusal(&stages, exit).is_some(), "{case}");
        }
        assert_eq!(
            refusal(&changed(&|p| p[1].callback = "2".into()), EXACT).unwrap(),
            "stage 2 callback must be smaller than stage 1"
        );
    }

    #[test]
    fn stage_start_json() {
        for text in ["null", "\"BREAKEVEN\"", "\"102.5\""] {
            let start: StageStart = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_string(&start).unwrap(), text);
        }
        for text in ["null", "\"BREAKEVEN\"", "102.5"] {
            let start: mochi_domain::AiStageStart = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_string(&start).unwrap(), text);
        }
        assert!(serde_json::from_str::<mochi_domain::AiStageStart>("\"soon\"").is_err());
        let none = r#"{"stopLoss":null,"takeProfit":null,"trailingStop":null}"#;
        let read: Protection = serde_json::from_str(none).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), none);
    }
}
