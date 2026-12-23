//! Agent template storage: built-ins come from code, user templates from SQLite, and deleting a
//! built-in only hides it until restored.

use mochi_core::staged;
use mochi_decimal::Dec;
use mochi_domain::{default_risk_settings, PositionSide, StagePlan, StageStart, TrailingKind};
use mochi_store::open_in_memory;
use mochi_store::templates::*;

fn fields(name: &str) -> AgentTemplateFields {
    AgentTemplateFields {
        name: name.into(),
        description: "mine".into(),
        strategy: "Buy dips".into(),
        timeframe: "5m".into(),
        interval_sec: 300,
        execution_mode: "SIGNAL".into(),
        risk: default_risk_settings(),
        use_news: true,
        allow_trailing_stop: false,
        learn_from_trades: false,
        risk_level: Some(RiskLevel::High),
    }
}

/// The most a built-in at each level may set: leverage, risk per trade and daily loss in percent.
/// Low is what a new agent starts with, so the level says when a preset goes beyond that.
fn ceiling(level: RiskLevel) -> (f64, f64, f64) {
    let defaults = default_risk_settings();
    match level {
        RiskLevel::Low => (
            defaults.max_leverage,
            defaults.max_risk_per_trade_pct,
            defaults.max_daily_loss_pct,
        ),
        RiskLevel::Medium => (10.0, 1.0, 3.0),
        RiskLevel::High => (10.0, 2.0, 6.0),
    }
}

#[test]
fn builtins_carry_the_lowest_risk_level_their_limits_fit() {
    let levels = [RiskLevel::Low, RiskLevel::Medium, RiskLevel::High];
    let builtins = builtin_agent_templates();
    for t in &builtins {
        assert!(t.built_in && t.id.starts_with(BUILTIN_PREFIX), "{}", t.id);
        assert_eq!(t.execution_mode, "SIGNAL", "{}", t.id);
        assert!(t.risk.require_stop_loss, "{}", t.id);
        assert!(
            t.risk.max_notional <= default_risk_settings().max_notional,
            "{}",
            t.id
        );
        let fits = levels.into_iter().find(|level| {
            let (leverage, per_trade, daily) = ceiling(*level);
            t.risk.max_leverage <= leverage
                && t.risk.max_risk_per_trade_pct <= per_trade
                && t.risk.max_daily_loss_pct <= daily
        });
        assert!(fits.is_some(), "{} is over the highest level", t.id);
        assert_eq!(t.risk_level, fits, "{}", t.id);
    }
    // A choice at each level, and no level crowded with the ones nobody asked for.
    let at = |level| {
        builtins
            .iter()
            .filter(|t| t.risk_level == Some(level))
            .count()
    };
    assert_eq!(levels.map(at), [2, 4, 2]);
}

/// Bybit and Binance accounts cannot hold stages, so an owner there needs one of each level too.
#[test]
fn every_risk_level_has_a_builtin_for_accounts_without_stages() {
    for level in [RiskLevel::Low, RiskLevel::Medium, RiskLevel::High] {
        assert!(
            builtin_agent_templates()
                .iter()
                .any(|t| t.risk_level == Some(level) && t.risk.staged_trailing_exit.is_none()),
            "{level:?}"
        );
    }
}

/// Costs reach a strategy only with this switch, so one that names them without it asks the model
/// to compare with a number it never gets.
#[test]
fn builtin_strategies_name_costs_only_when_they_are_sent() {
    for t in builtin_agent_templates() {
        assert!(
            t.learn_from_trades || !t.strategy.contains("roundTripCostPct"),
            "{}",
            t.id
        );
    }
}

/// The risk engine refuses a staged entry that carries a stop loss, a take profit or a single
/// trailing stop, so a strategy that asks for one would keep its agent from ever trading.
#[test]
fn staged_strategies_ask_for_stages_the_risk_engine_accepts() {
    let d = |s: &str| Dec::parse(s).unwrap();
    // Stage 2's size, and in stage 1 callbacks: stage 2's callback, stage 3's start and callback.
    let cases = [
        ("builtin_staged_pullback", (50, "0.6", "2", "0.4")),
        ("builtin_fast_staged_pullback", (50, "0.7", "2", "0.5")),
        ("builtin_staged_breakout", (30, "0.8", "3", "0.5")),
    ];
    let staged_presets: Vec<_> = builtin_agent_templates()
        .into_iter()
        .filter(|t| t.risk.staged_trailing_exit.is_some())
        .collect();
    assert_eq!(staged_presets.len(), cases.len());

    for (id, (size, second, start, third)) in cases {
        let preset = staged_presets.iter().find(|t| t.id == id).expect(id);
        let text = &preset.strategy;
        for part in [
            "leave stopLoss and takeProfit null".to_string(),
            format!("Stage 2 closes {size}, starts at BREAKEVEN and has a callback of about {second}x stage 1's"),
            format!("Stage 3 closes 100, starts at a price about {start}x stage 1's callback beyond the entry"),
            format!("and has a callback of about {third}x stage 1's"),
        ] {
            assert!(text.contains(&part), "{id}: {part}: {text}");
        }
        for part in [
            "activationPrice",
            "Set the stop loss",
            "Set the take profit",
        ] {
            assert!(!text.contains(part), "{id}: {part}: {text}");
        }
        // An agent has one exit or the other: the agent routes refuse both.
        assert!(!preset.risk.trail_instead_of_take_profit, "{id}");
        // The strategy compares a callback with roundTripCostPct, which only this switch sends.
        assert!(
            text.contains("roundTripCostPct") && preset.learn_from_trades,
            "{id}"
        );

        // An entry at 100 with a stage 1 callback of 0.5: a calm hour, where the starts are
        // closest together.
        let first = d("0.5");
        let of = |times: &str| first.mul(&d(times));
        let plan = |callback: String, size_pct, start| StagePlan {
            kind: TrailingKind::Spread,
            callback,
            size_pct,
            start,
        };
        for side in [PositionSide::Long, PositionSide::Short] {
            let from = match side {
                PositionSide::Long => d("100").add(&of(start)),
                PositionSide::Short => d("100").sub(&of(start)),
            };
            let stages = [
                plan(first.to_fixed(), 100, StageStart::AtOnce),
                plan(of(second).to_fixed(), size, StageStart::Breakeven),
                plan(
                    of(third).to_fixed(),
                    100,
                    StageStart::Price(from.to_fixed()),
                ),
            ];
            let refused = staged::agent_refusal(
                side,
                &d("100"),
                &stages,
                &preset.risk.staged_trailing_exit.unwrap(),
                &d("0.12"),
                &d("0.01"),
            );
            assert_eq!(refused.unwrap(), None, "{id}");
        }
    }
}

/// An agent sees candles of its own timeframe only, so a preset that asks the model to compare
/// another timeframe asks for data it never gets.
#[test]
fn builtin_strategies_use_only_the_agents_timeframe() {
    for t in builtin_agent_templates() {
        let text = t.strategy.to_lowercase();
        for tf in ["1m", "5m", "15m", "1h", "4h"] {
            if tf == t.timeframe {
                continue;
            }
            let other_tf = text
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == tf);
            assert!(!other_tf, "{} mentions {tf}: {}", t.id, t.strategy);
        }
    }
}

#[test]
fn user_templates_round_trip() {
    let conn = open_in_memory().unwrap();
    let builtins = builtin_agent_templates().len();
    assert_eq!(list_agent_templates(&conn).unwrap().len(), builtins);

    let saved = insert_agent_template(&conn, "tpl_1", &fields("Mine")).unwrap();
    assert!(!saved.built_in);
    assert_eq!(saved.name, "Mine");
    assert!(saved.use_news);
    assert_eq!(saved.risk, default_risk_settings());
    assert_eq!(saved.risk_level, Some(RiskLevel::High));
    assert!(saved.created_at.is_some());

    let list = list_agent_templates(&conn).unwrap();
    assert_eq!(list.len(), builtins + 1);
    assert_eq!(list.last().unwrap().id, "tpl_1");

    let mut edit = fields("Renamed");
    edit.risk.max_leverage = 2.0;
    edit.risk_level = None;
    let updated = update_agent_template(&conn, "tpl_1", &edit)
        .unwrap()
        .unwrap();
    assert_eq!(updated.name, "Renamed");
    assert_eq!(updated.risk.max_leverage, 2.0);
    assert_eq!(updated.risk_level, None);
    assert_eq!(updated.created_at, saved.created_at);

    assert!(update_agent_template(&conn, "missing", &edit)
        .unwrap()
        .is_none());
    assert!(delete_agent_template(&conn, "tpl_1").unwrap());
    assert!(!delete_agent_template(&conn, "tpl_1").unwrap());
    assert!(get_agent_template(&conn, "tpl_1").unwrap().is_none());
}

#[test]
fn builtins_hide_and_restore() {
    let conn = open_in_memory().unwrap();
    let first = builtin_agent_templates()[0].id.clone();
    insert_agent_template(&conn, "tpl_keep", &fields("Keep")).unwrap();

    assert!(update_agent_template(&conn, &first, &fields("x"))
        .unwrap()
        .is_none());
    assert!(delete_agent_template(&conn, &first).unwrap());
    assert!(!delete_agent_template(&conn, &first).unwrap());
    assert!(get_agent_template(&conn, &first).unwrap().is_none());
    assert!(!list_agent_templates(&conn)
        .unwrap()
        .iter()
        .any(|t| t.id == first));

    assert_eq!(restore_builtin_agent_templates(&conn).unwrap(), 1);
    let list = list_agent_templates(&conn).unwrap();
    assert_eq!(list[0].id, first);
    assert!(list.iter().any(|t| t.id == "tpl_keep"));
    assert!(!delete_agent_template(&conn, "builtin_unknown").unwrap());
}
