//! What a model is told when its agent exits in stages.

use mochi_ai::{
    build_multi_system_prompt, build_system_prompt, build_user_prompt, with_staged_exit,
    MarketContext,
};
use mochi_domain::StagedExit;
use serde_json::{json, Value};

const EXACT: StagedExit = StagedExit {
    count: 3,
    exact: true,
};

#[test]
fn staged_prompts_say_how_many_stages_and_nothing_changes_without_the_setting() {
    let plain = build_system_prompt(false);
    assert_eq!(with_staged_exit(plain.clone(), None), plain);

    for system in [plain, build_multi_system_prompt(false)] {
        let exact = with_staged_exit(system.clone(), Some(&EXACT));
        for text in ["exactly 3 stages", "\"trailingStages\":", "BREAKEVEN"] {
            assert!(exact.contains(text), "{text}: {exact}");
        }
        // The plain rules that no longer hold are replaced, not contradicted further down.
        for text in [
            "need a stopLoss",
            "null removes it",
            "from your stop distance",
        ] {
            assert!(!exact.contains(text), "{text}: {exact}");
        }
        assert!(!exact.contains("\"trailingStop\""), "{exact}");
        let up_to = StagedExit {
            count: 5,
            exact: false,
        };
        assert!(with_staged_exit(system.clone(), Some(&up_to)).contains("1 to 5 stages"));
        let one = StagedExit {
            count: 1,
            exact: true,
        };
        assert!(with_staged_exit(system, Some(&one)).contains("exactly 1 stage "));
    }
}

/// The first golden context with an open position.
fn context_with_position() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../golden/ai.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut found = None;
    fn walk(v: &Value, found: &mut Option<Value>) {
        if found.is_none() {
            if v["position"]["entryPrice"].is_string() && v["symbol"].is_string() {
                *found = Some(v.clone());
            }
            match v {
                Value::Array(a) => a.iter().for_each(|v| walk(v, found)),
                Value::Object(o) => o.values().for_each(|v| walk(v, found)),
                _ => {}
            }
        }
    }
    walk(&fixture, &mut found);
    found.expect("the fixture has a position")
}

#[test]
fn a_position_lists_its_stages() {
    let mut context = context_with_position();
    let read = |v: &Value| serde_json::from_value::<MarketContext>(v.clone()).unwrap();
    assert!(!build_user_prompt(&read(&context), false).contains("trailingStages"));
    context["position"]["trailingStages"] = json!([
        { "stage": 1, "kind": "SPREAD", "callback": "2", "activationPrice": null, "extreme": "104",
          "triggerPrice": "102", "sizePct": 100, "quantity": "1" },
        { "stage": 3, "kind": "SPREAD", "callback": "0.5", "activationPrice": "105",
          "extreme": null, "triggerPrice": null, "sizePct": 100, "quantity": "1" },
    ]);
    context["position"]["endedStages"] = json!([
        { "stage": 2, "status": "FILLED" }, { "stage": 4, "status": "REJECTED" },
    ]);
    let prompt = build_user_prompt(&read(&context), false);
    let start = prompt
        .find("\"trailingStages\":")
        .expect("stages are listed");
    let list = &prompt[start + "\"trailingStages\":".len()..];
    let list = &list[..=list.find(']').unwrap()];
    assert_eq!(
        serde_json::from_str::<Value>(list).unwrap(),
        json!([
            { "stage": 1, "status": "tracking", "kind": "SPREAD", "callback": "2", "sizePct": 100, "quantity": "1",
              "activationPrice": null, "triggerPrice": "102" },
            { "stage": 2, "status": "filled" },
            { "stage": 3, "status": "waiting", "kind": "SPREAD", "callback": "0.5", "sizePct": 100, "quantity": "1",
              "activationPrice": "105", "triggerPrice": null },
            { "stage": 4, "status": "refused" },
        ])
    );
}
