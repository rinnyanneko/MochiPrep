//! Node's `packages/core/src/trading/protection.ts`: whether a protection change can only lower a
//! position's risk. It decides which changes a disarmed real-money account may still make.

use mochi_decimal::{Dec, DecError};
use mochi_domain::{PositionSide, Protection, TrailingStage, TrailingStopSpec};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProtectionChangeClass {
    ReducesRisk,
    NeedsArmed,
}

/// Two optional prices, compared as numbers so `95` equals `95.00`.
pub fn same_price(a: Option<&str>, b: Option<&str>) -> Result<bool, DecError> {
    match (a, b) {
        (Some(a), Some(b)) => Ok(Dec::parse(a)?.eq_value(&Dec::parse(b)?)),
        (a, b) => Ok(a.is_none() && b.is_none()),
    }
}

/// Same kind, callback and activation, compared as numbers so `0.01` equals `0.010`.
pub fn same_trailing(
    a: Option<&TrailingStopSpec>,
    b: Option<&TrailingStopSpec>,
) -> Result<bool, DecError> {
    let (Some(a), Some(b)) = (a, b) else {
        return Ok(a.is_none() && b.is_none());
    };
    Ok(a.kind == b.kind
        && Dec::parse(&a.callback)?.eq_value(&Dec::parse(&b.callback)?)
        && same_price(a.activation_price.as_deref(), b.activation_price.as_deref())?)
}

/// Whether every stage in `was` is still in `next`, as it was or with a smaller callback, each by a
/// stage of its own. Stages come on top of one another, so one more only closes earlier.
fn stages_kept(was: &[TrailingStage], next: &[TrailingStage]) -> Result<bool, DecError> {
    let mut left: Vec<&TrailingStage> = next.iter().collect();
    for old in was {
        let mut kept = None;
        for (i, new) in left.iter().enumerate() {
            if new.size_pct >= old.size_pct
                && new.spec.kind == old.spec.kind
                && same_price(
                    old.spec.activation_price.as_deref(),
                    new.spec.activation_price.as_deref(),
                )?
                && Dec::parse(&new.spec.callback)?.lte(&Dec::parse(&old.spec.callback)?)
            {
                // Its own number first: another stage may need the first that fits.
                if new.stage == old.stage {
                    kept = Some(i);
                    break;
                }
                kept = kept.or(Some(i));
            }
        }
        match kept {
            Some(i) => left.remove(i),
            None => return Ok(false),
        };
    }
    Ok(true)
}

/// Whether a protection change can only lower the risk of a position, in which case it is allowed
/// on a disarmed real account just like an exit. Anything not provably safer needs arming,
/// take-profit changes included: a target closes at a profit, but moving or adding one is still a
/// trading decision. An unreadable price is an error, as decimal.js throws on one.
pub fn classify_protection_change(
    side: PositionSide,
    before: &Protection,
    after: &Protection,
) -> Result<ProtectionChangeClass, DecError> {
    let stop_safe = {
        let (was, next) = (before.stop_loss.as_deref(), after.stop_loss.as_deref());
        if same_price(was, next)? {
            true
        } else {
            match (was, next) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some(was), Some(next)) => {
                    let (was, next) = (Dec::parse(was)?, Dec::parse(next)?);
                    match side {
                        PositionSide::Long => next.gt(&was),
                        PositionSide::Short => next.lt(&was),
                    }
                }
            }
        }
    };
    let trail_safe = {
        let (was, next) = (before.trailing_stop.as_ref(), after.trailing_stop.as_ref());
        if same_trailing(was, next)? {
            true
        } else {
            match (was, next) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some(was), Some(next)) => {
                    was.kind == next.kind
                        && same_price(
                            was.activation_price.as_deref(),
                            next.activation_price.as_deref(),
                        )?
                        && Dec::parse(&next.callback)?.lt(&Dec::parse(&was.callback)?)
                }
            }
        }
    };
    let stages_safe = stages_kept(&before.trailing_stages, &after.trailing_stages)?;
    let target_safe = same_price(before.take_profit.as_deref(), after.take_profit.as_deref())?;
    Ok(if stop_safe && trail_safe && stages_safe && target_safe {
        ProtectionChangeClass::ReducesRisk
    } else {
        ProtectionChangeClass::NeedsArmed
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mochi_domain::TrailingKind;
    use ProtectionChangeClass::{NeedsArmed, ReducesRisk};

    fn stage(stage: u32, callback: &str, size_pct: u32, start: Option<&str>) -> TrailingStage {
        TrailingStage {
            stage,
            spec: TrailingStopSpec {
                kind: TrailingKind::Ratio,
                callback: callback.into(),
                activation_price: start.map(String::from),
            },
            size_pct,
        }
    }

    fn with(stages: &[TrailingStage]) -> Protection {
        Protection {
            stop_loss: Some("90".into()),
            take_profit: None,
            trailing_stop: None,
            trailing_stages: stages.to_vec(),
        }
    }

    #[test]
    fn stages_only_lower_the_risk_when_none_is_lost_or_loosened() {
        let wide = stage(1, "0.02", 100, None);
        let half = stage(2, "0.01", 50, Some("105"));
        let both = [wide.clone(), half.clone()];
        let class = |before: &[TrailingStage], after: &[TrailingStage]| {
            classify_protection_change(PositionSide::Long, &with(before), &with(after)).unwrap()
        };
        assert_eq!(class(&both, &both), ReducesRisk);
        assert_eq!(class(&[], &both), ReducesRisk, "added");
        assert_eq!(class(&both[..1], &both), ReducesRisk, "one more");
        let tighter = stage(3, "0.0100", 50, Some("105.0"));
        assert_eq!(class(&both, &[wide.clone(), tighter]), ReducesRisk);
        for (case, after) in [
            ("all removed", vec![]),
            ("one removed", vec![wide.clone()]),
            (
                "wider",
                vec![wide.clone(), stage(2, "0.011", 50, Some("105"))],
            ),
            (
                "smaller",
                vec![wide.clone(), stage(2, "0.01", 40, Some("105"))],
            ),
            (
                "starts elsewhere",
                vec![wide.clone(), stage(2, "0.01", 50, Some("106"))],
            ),
        ] {
            assert_eq!(class(&both, &after), NeedsArmed, "{case}");
        }
        // One stage cannot stand in for two.
        let twin = stage(2, "0.02", 100, None);
        assert_eq!(class(&[wide.clone(), twin], &[wide]), NeedsArmed);
    }
}
