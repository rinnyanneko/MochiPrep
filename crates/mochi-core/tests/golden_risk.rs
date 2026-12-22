use mochi_core::risk::{evaluate_risk, RiskInput};
use mochi_domain::registry::Instruments;
use serde_json::Value;

fn golden() -> Vec<Value> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../golden/risk.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn verdicts_match_typescript() {
    let instruments = Instruments::with_defaults();
    let cases = golden();
    assert!(cases.len() >= 100, "the fixture should be broad");
    for (index, case) in cases.iter().enumerate() {
        let input: RiskInput = serde_json::from_value(case["input"].clone()).unwrap();
        let got = serde_json::to_value(evaluate_risk(&input, &instruments)).unwrap();
        // Comparing whole values checks every detail string and the order of `checks`.
        assert_eq!(got, case["output"], "case {index}: {}", case["input"]);
    }
}

#[test]
fn nonfinite_inputs_and_timestamp_overflow_fail_closed_even_for_hold() {
    let cases = golden();
    let base: RiskInput = serde_json::from_value(cases[0]["input"].clone()).unwrap();
    let instruments = Instruments::with_defaults();
    for field in 0..12 {
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut input = base.clone();
            input.decision.action = mochi_domain::AiAction::Hold;
            match field {
                0 => input.settings.max_leverage = invalid,
                1 => input.settings.max_risk_per_trade_pct = invalid,
                2 => input.settings.max_daily_loss_pct = invalid,
                3 => input.settings.max_open_positions = invalid,
                4 => input.settings.max_quote_age_sec = invalid,
                5 => input.settings.max_notional = invalid,
                6 => input.decision.confidence = invalid,
                7 => input.decision.entry_price = Some(invalid),
                8 => input.decision.stop_loss = Some(invalid),
                9 => input.decision.take_profit = Some(invalid),
                10 => {
                    input.decision.trailing_stop = Some(Some(mochi_domain::AiTrailingStop {
                        kind: mochi_domain::TrailingKind::Ratio,
                        callback: invalid,
                        activation_price: None,
                    }))
                }
                _ => {
                    input.decision.trailing_stop = Some(Some(mochi_domain::AiTrailingStop {
                        kind: mochi_domain::TrailingKind::Ratio,
                        callback: 0.01,
                        activation_price: Some(invalid),
                    }))
                }
            }
            let result = evaluate_risk(&input, &instruments);
            assert!(!result.approved, "field {field}");
            assert!(result.checks.iter().any(|c| c.id == "input" && !c.passed));
        }
    }
    let mut input = base;
    input.now = i64::MAX;
    input.quote.as_mut().unwrap().ts = i64::MIN;
    let result = evaluate_risk(&input, &instruments);
    assert!(!result.approved);
    assert_eq!(result.checks.last().unwrap().id, "input");
}

#[test]
fn a_confidence_floor_refuses_only_new_positions_below_it() {
    let instruments = Instruments::with_defaults();
    let cases = golden();
    let approved_entry = cases
        .iter()
        .map(|case| serde_json::from_value::<RiskInput>(case["input"].clone()).unwrap())
        .find(|input| {
            matches!(
                input.decision.action,
                mochi_domain::AiAction::Long | mochi_domain::AiAction::Short
            ) && evaluate_risk(input, &instruments).approved
        })
        .expect("the fixture has an approved entry");
    let confidence = approved_entry.decision.confidence;

    let mut input = approved_entry.clone();
    input.settings.min_confidence = confidence;
    let result = evaluate_risk(&input, &instruments);
    assert!(result.approved, "a confidence at the floor passes");
    assert!(result
        .checks
        .iter()
        .any(|c| c.id == "confidence" && c.passed));

    input.decision.confidence = confidence - 0.01;
    let result = evaluate_risk(&input, &instruments);
    assert!(!result.approved);
    assert!(result
        .rejection_reasons
        .iter()
        .any(|r| r.starts_with("Confidence threshold: model says")));

    // Exits never wait on the model being sure.
    let close = cases
        .iter()
        .map(|case| serde_json::from_value::<RiskInput>(case["input"].clone()).unwrap())
        .find(|input| {
            input.decision.action == mochi_domain::AiAction::Close
                && evaluate_risk(input, &instruments).approved
        })
        .expect("the fixture has an approved close");
    let mut input = close;
    input.settings.min_confidence = 1.0;
    input.decision.confidence = 0.0;
    let result = evaluate_risk(&input, &instruments);
    assert!(result.approved);
    assert!(result.checks.iter().all(|c| c.id != "confidence"));
}

#[test]
fn settings_without_a_floor_serialize_as_before() {
    let settings = mochi_domain::default_risk_settings();
    let text = serde_json::to_string(&settings).unwrap();
    assert!(!text.contains("minConfidence"), "{text}");
    let floor = mochi_domain::RiskSettings {
        min_confidence: 0.65,
        ..settings
    };
    let value = serde_json::to_value(&floor).unwrap();
    assert_eq!(value["minConfidence"], serde_json::json!(0.65));
}

fn approved(instruments: &Instruments, pick: impl Fn(&RiskInput) -> bool) -> RiskInput {
    golden()
        .iter()
        .map(|case| serde_json::from_value::<RiskInput>(case["input"].clone()).unwrap())
        .find(|input| pick(input) && evaluate_risk(input, instruments).approved)
        .expect("the fixture has such a case")
}

#[test]
fn trailing_instead_of_take_profit_needs_an_activated_trail_and_no_target() {
    let instruments = Instruments::with_defaults();
    let entry = approved(&instruments, |input| {
        input.decision.action == mochi_domain::AiAction::Long
            && input.decision.order_type == mochi_domain::EntryOrderType::Market
    });
    let ask: f64 = entry.quote.as_ref().unwrap().ask.parse().unwrap();
    let mut input = entry.clone();
    input.settings.trail_instead_of_take_profit = true;
    // The setting turns trailing stops on, whatever the agent's own switch says.
    input.allow_trailing_stop = false;
    let reasons = |input: &RiskInput| evaluate_risk(input, &instruments).rejection_reasons;

    input.decision.take_profit = Some(ask * 1.05);
    input.decision.trailing_stop = None;
    assert!(reasons(&input)
        .iter()
        .any(|r| r == "Trailing exit: this agent exits by trailing stop: no take profit"));

    input.decision.take_profit = None;
    assert!(reasons(&input)
        .iter()
        .any(|r| r.contains("needs a trailing stop with an activation price")));

    let trail = |activation: Option<f64>| {
        Some(Some(mochi_domain::AiTrailingStop {
            kind: mochi_domain::TrailingKind::Ratio,
            callback: 0.01,
            activation_price: activation,
        }))
    };
    input.decision.trailing_stop = trail(None);
    assert!(!evaluate_risk(&input, &instruments).approved);

    input.decision.trailing_stop = trail(Some(ask * 1.01));
    let result = evaluate_risk(&input, &instruments);
    assert!(result.approved, "{:?}", result.rejection_reasons);
    assert!(result
        .checks
        .iter()
        .any(|c| c.id == "exit-style" && c.passed));

    // An activation price behind the entry is refused by the trailing rule itself.
    input.decision.trailing_stop = trail(Some(ask * 0.99));
    assert!(!evaluate_risk(&input, &instruments).approved);

    // Exits are never held back by it.
    let mut close = approved(&instruments, |input| {
        input.decision.action == mochi_domain::AiAction::Close
    });
    close.settings.trail_instead_of_take_profit = true;
    assert!(evaluate_risk(&close, &instruments).approved);
}

#[test]
fn trailing_instead_of_take_profit_lets_protect_keep_but_not_set_a_target() {
    let instruments = Instruments::with_defaults();
    let protect = approved(&instruments, |input| {
        input.decision.action == mochi_domain::AiAction::Protect
            && input.decision.take_profit.is_some()
            && input.protection.is_some()
    });
    let target = protect.decision.take_profit.unwrap();
    let mut input = protect.clone();
    input.settings.trail_instead_of_take_profit = true;
    input.protection.as_mut().unwrap().take_profit = Some(target.to_string());
    let result = evaluate_risk(&input, &instruments);
    assert!(result.approved, "{:?}", result.rejection_reasons);

    input.protection.as_mut().unwrap().take_profit = None;
    assert!(evaluate_risk(&input, &instruments)
        .rejection_reasons
        .iter()
        .any(|r| r.contains("no new take profit")));

    input.decision.take_profit = None;
    assert!(evaluate_risk(&input, &instruments).approved);
}

#[test]
fn settings_without_trailing_exits_serialize_as_before() {
    let settings = mochi_domain::default_risk_settings();
    assert!(!serde_json::to_string(&settings)
        .unwrap()
        .contains("trailInsteadOfTakeProfit"));
    let on = mochi_domain::RiskSettings {
        trail_instead_of_take_profit: true,
        ..settings
    };
    assert_eq!(
        serde_json::to_value(&on).unwrap()["trailInsteadOfTakeProfit"],
        serde_json::json!(true)
    );
}

#[test]
fn trailing_instead_of_take_profit_keeps_the_stop_loss_required() {
    let instruments = Instruments::with_defaults();
    let mut input = approved(&instruments, |input| {
        input.decision.action == mochi_domain::AiAction::Long
            && input.decision.order_type == mochi_domain::EntryOrderType::Market
    });
    let ask: f64 = input.quote.as_ref().unwrap().ask.parse().unwrap();
    input.settings.require_stop_loss = false;
    input.settings.trail_instead_of_take_profit = true;
    input.decision.take_profit = None;
    input.decision.stop_loss = None;
    input.decision.trailing_stop = Some(Some(mochi_domain::AiTrailingStop {
        kind: mochi_domain::TrailingKind::Ratio,
        callback: 0.01,
        activation_price: Some(ask * 1.01),
    }));
    assert!(evaluate_risk(&input, &instruments)
        .rejection_reasons
        .iter()
        .any(|r| r.contains("must carry a stop loss")));
}

#[test]
fn trailing_instead_of_take_profit_keeps_protect_from_removing_the_trail() {
    let instruments = Instruments::with_defaults();
    let protect = approved(&instruments, |input| {
        input.decision.action == mochi_domain::AiAction::Protect && input.protection.is_some()
    });
    let mut input = protect.clone();
    input.settings.trail_instead_of_take_profit = true;
    input.decision.take_profit = None;
    input.protection.as_mut().unwrap().take_profit = None;
    input.protection.as_mut().unwrap().trailing_stop = Some(mochi_domain::TrailingStopSpec {
        kind: mochi_domain::TrailingKind::Ratio,
        callback: "0.01".into(),
        activation_price: None,
    });
    // Leaving the trail alone is fine; removing it is not.
    input.decision.trailing_stop = None;
    let result = evaluate_risk(&input, &instruments);
    assert!(result.approved, "{:?}", result.rejection_reasons);
    input.decision.trailing_stop = Some(None);
    assert!(evaluate_risk(&input, &instruments)
        .rejection_reasons
        .iter()
        .any(|r| r == "Trailing exit: this agent exits by trailing stop: keep the trailing stop"));

    // With no trail in force there is nothing to remove.
    input.protection.as_mut().unwrap().trailing_stop = None;
    let result = evaluate_risk(&input, &instruments);
    assert!(result.approved, "{:?}", result.rejection_reasons);
}

/// An approved LONG market entry turned into a staged one: 2%, 1.2% and 0.5% callbacks.
fn staged_entry(instruments: &Instruments) -> RiskInput {
    let mut input = approved(instruments, |input| {
        input.decision.action == mochi_domain::AiAction::Long
            && input.decision.order_type == mochi_domain::EntryOrderType::Market
    });
    let ask: f64 = input.quote.as_ref().unwrap().ask.parse().unwrap();
    input.settings.staged_trailing_exit = Some(mochi_domain::StagedExit {
        count: 3,
        exact: true,
    });
    input.allow_trailing_stop = false;
    input.decision.stop_loss = None;
    input.decision.take_profit = None;
    // The prompt tells the model to write null here, which is not a trailing stop.
    input.decision.trailing_stop = Some(None);
    input.decision.trailing_stages = Some(
        serde_json::from_value(serde_json::json!({ "kind": "RATIO", "stages": [
            { "callback": 0.02, "sizePct": 100, "start": null },
            { "callback": 0.012, "sizePct": 50, "start": "BREAKEVEN" },
            { "callback": 0.005, "sizePct": 100, "start": ask * 1.05 },
        ]}))
        .unwrap(),
    );
    input
}

fn staged_check(input: &RiskInput, instruments: &Instruments) -> Option<bool> {
    evaluate_risk(input, instruments)
        .checks
        .iter()
        .find(|c| c.id == "staged-exit")
        .map(|c| c.passed)
}

#[test]
fn staged_entry_is_sized_by_the_derived_stop() {
    let instruments = Instruments::with_defaults();
    let input = staged_entry(&instruments);
    let result = evaluate_risk(&input, &instruments);
    assert!(result.approved, "{:?}", result.rejection_reasons);
    let mut sized = result.sized.unwrap();
    let stop = sized.stop_loss.take().expect("the derived stop");
    let ask: f64 = input.quote.as_ref().unwrap().ask.parse().unwrap();
    let away = 1.0 - stop.parse::<f64>().unwrap() / ask;
    // 1.1 callbacks of 2%, and up to one 0.1 tick more from rounding away from the entry.
    assert!(
        (0.022..0.022 + 0.1 / ask).contains(&away),
        "{stop} from {ask}"
    );

    // The same trade with that stop written by the model and the setting off.
    let mut plain = input;
    plain.settings.staged_trailing_exit = None;
    plain.decision.trailing_stages = None;
    plain.decision.trailing_stop = None;
    plain.decision.stop_loss = Some(stop.parse().unwrap());
    let plain = evaluate_risk(&plain, &instruments);
    assert_eq!(plain.sized.unwrap(), sized);
    for id in ["stop-loss", "stop-before-liq"] {
        let find = |checks: &[mochi_domain::RiskCheck]| {
            checks.iter().find(|c| c.id == id).cloned().unwrap()
        };
        assert_eq!(find(&result.checks), find(&plain.checks));
    }
}

#[test]
fn staged_entry_refusals() {
    let instruments = Instruments::with_defaults();
    let base = staged_entry(&instruments);
    let ask: f64 = base.quote.as_ref().unwrap().ask.parse().unwrap();
    type Change = fn(&mut RiskInput, f64);
    let cases: [(&str, Change); 7] = [
        ("no stages", |i, _| i.decision.trailing_stages = None),
        ("its own stop", |i, ask| {
            i.decision.stop_loss = Some(ask * 0.9)
        }),
        ("a target", |i, ask| {
            i.decision.take_profit = Some(ask * 1.1)
        }),
        ("a single trailing stop", |i, _| {
            i.decision.trailing_stop = Some(Some(mochi_domain::AiTrailingStop {
                kind: mochi_domain::TrailingKind::Ratio,
                callback: 0.01,
                activation_price: None,
            }))
        }),
        ("too few stages", |i, _| {
            i.decision.trailing_stages.as_mut().unwrap().stages.pop();
        }),
        ("a malformed size", |i, _| {
            i.decision.trailing_stages.as_mut().unwrap().stages[1].size_pct = 0
        }),
        ("an exchange that cannot", |i, _| {
            i.stages_unavailable = Some("Bybit does not hold trailing stages".into())
        }),
    ];
    for (case, change) in cases {
        let mut input = base.clone();
        change(&mut input, ask);
        assert_eq!(staged_check(&input, &instruments), Some(false), "{case}");
        assert!(!evaluate_risk(&input, &instruments).approved, "{case}");
    }
    let mut input = base;
    input.decision.trailing_stages.as_mut().unwrap().stages[0].callback = f64::NAN;
    assert!(!evaluate_risk(&input, &instruments).approved);
}

#[test]
fn staged_stages_without_the_setting_are_refused() {
    let instruments = Instruments::with_defaults();
    let mut input = staged_entry(&instruments);
    input.settings.staged_trailing_exit = None;
    assert_eq!(staged_check(&input, &instruments), Some(false));
    input.decision.action = mochi_domain::AiAction::Hold;
    assert_eq!(staged_check(&input, &instruments), Some(false));
    // With the setting on, HOLD still has no use for stages.
    let mut hold = staged_entry(&instruments);
    hold.decision.action = mochi_domain::AiAction::Hold;
    assert_eq!(staged_check(&hold, &instruments), Some(false));
    hold.decision.trailing_stages = None;
    assert!(evaluate_risk(&hold, &instruments).approved);
}

#[test]
fn staged_protect_only_tightens_the_stop() {
    let instruments = Instruments::with_defaults();
    let mut input = approved(&instruments, |input| {
        input.decision.action == mochi_domain::AiAction::Protect
            && input.decision.stop_loss.is_some()
            && input.protection.is_some()
            && input.open_positions[0].side == mochi_domain::PositionSide::Long
    });
    let last: f64 = input.quote.as_ref().unwrap().last.parse().unwrap();
    input.settings.staged_trailing_exit = Some(mochi_domain::StagedExit {
        count: 3,
        exact: false,
    });
    input.decision.take_profit = None;
    input.decision.trailing_stop = Some(None);
    input.protection.as_mut().unwrap().take_profit = None;
    input.protection.as_mut().unwrap().stop_loss = Some((last * 0.98).to_string());

    input.decision.stop_loss = Some(last * 0.99);
    let result = evaluate_risk(&input, &instruments);
    assert!(result.approved, "{:?}", result.rejection_reasons);

    let refused = |change: &dyn Fn(&mut RiskInput)| {
        let mut input = input.clone();
        change(&mut input);
        !evaluate_risk(&input, &instruments).approved
    };
    assert!(refused(&|i| i.decision.stop_loss = Some(last * 0.9799)));
    assert!(refused(&|i| i.decision.stop_loss = None));
    assert!(refused(&|i| i.decision.take_profit = Some(last * 1.1)));
    assert!(refused(&|i| {
        i.decision.trailing_stop = Some(Some(mochi_domain::AiTrailingStop {
            kind: mochi_domain::TrailingKind::Ratio,
            callback: 0.01,
            activation_price: None,
        }))
    }));
    assert!(refused(&|i| {
        i.decision.trailing_stages = staged_entry(&instruments).decision.trailing_stages
    }));
}

#[test]
fn a_callback_of_everything_is_refused_not_an_error() {
    let instruments = Instruments::with_defaults();
    let mut input = staged_entry(&instruments);
    // A model writing 1 for 1%.
    input.decision.trailing_stages.as_mut().unwrap().stages[0].callback = 1.0;
    assert_eq!(staged_check(&input, &instruments), Some(false));
    let result = evaluate_risk(&input, &instruments);
    assert!(result.checks.iter().all(|c| c.id != "input"), "{result:?}");
}

#[test]
fn a_stage_too_small_to_place_is_in_the_record() {
    let instruments = Instruments::with_defaults();
    let mut input = staged_entry(&instruments);
    let whole = evaluate_risk(&input, &instruments);
    let detail = |result: &mochi_domain::RiskResult| {
        let sizing = result.checks.iter().find(|c| c.id == "sizing").unwrap();
        sizing.detail.clone()
    };
    assert!(!detail(&whole).contains("left out"));
    // Room for the smallest order only: half of it cannot be placed.
    let smallest = &instruments.get(&input.symbol).unwrap().min_quantity;
    let price: f64 = whole.sized.unwrap().reference_price.parse().unwrap();
    input.settings.max_notional = smallest.parse::<f64>().unwrap() * price * 1.01;
    let result = evaluate_risk(&input, &instruments);
    assert!(result.approved, "{result:?}");
    assert!(
        detail(&result).ends_with("stage 2 is below the minimum size and is left out"),
        "{}",
        detail(&result)
    );
}
