//! Strict model JSON parsing. Only the runner may execute the validated result.
use mochi_domain::{jsnum::js_trim, AiDecisionData};
use serde_json::Value;

/// Accept bare JSON or one fenced block; return only schema-validated model data.
/// Numeric overflow, isolated surrogate escapes and excessive JSON depth are safely rejected.
pub fn parse_decision(text: &str) -> Result<AiDecisionData, String> {
    let value: Value = serde_json::from_str(unfenced(text))
        .map_err(|_| "Response is not valid JSON".to_string())?;
    checked_decision(&value)
}

/// The answer for an agent that trades several pairs: `{"decisions": [...]}` and nothing else,
/// one decision per pair. The outer `Err` refuses the whole answer. Otherwise each pair, in
/// `symbols` order, gets its own validated decision or the reason it has none: missing, given
/// more than once, or failing the same schema [`parse_decision`] applies. A decision for a pair
/// the agent was not asked about is never used.
pub fn parse_decisions(
    text: &str,
    symbols: &[String],
) -> Result<Vec<Result<AiDecisionData, String>>, String> {
    let value: Value = serde_json::from_str(unfenced(text))
        .map_err(|_| "Response is not valid JSON".to_string())?;
    let items = match &value {
        Value::Object(map) if map.len() == 1 => match map.get("decisions") {
            Some(Value::Array(items)) => items,
            _ => return Err(ONLY_DECISIONS.to_string()),
        },
        _ => return Err(ONLY_DECISIONS.to_string()),
    };
    // Extra entries can only be duplicates or other pairs; a bound keeps a runaway answer cheap.
    if items.len() > symbols.len() * 2 {
        return Err(format!(
            "Response has {} decisions for {} pairs",
            items.len(),
            symbols.len()
        ));
    }
    let mut found: Vec<Option<Result<AiDecisionData, String>>> =
        symbols.iter().map(|_| None).collect();
    for item in items {
        let Some(index) = item
            .get("symbol")
            .and_then(Value::as_str)
            .and_then(|symbol| symbols.iter().position(|s| s == symbol))
        else {
            continue;
        };
        // Two answers for one pair: neither is trusted, however many more follow.
        found[index] = Some(if found[index].is_some() {
            Err(format!("More than one decision for {}", symbols[index]))
        } else {
            checked_decision(item)
        });
    }
    Ok(found
        .into_iter()
        .zip(symbols)
        .map(|(decision, symbol)| {
            decision.unwrap_or_else(|| Err(format!("No decision for {symbol}")))
        })
        .collect())
}

/// A pair the model chose for the agent, with its reason as it wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub symbol: String,
    pub reason: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Picks {
    /// Best first.
    pub ranked: Vec<Pick>,
    /// The picks that cannot be used, by the symbol the model wrote, and why.
    pub ignored: Vec<(String, &'static str)>,
}

/// The answer to a scan: `{"picks": [{"symbol": ..., "reason": ...}]}` and nothing else, best
/// first. An empty list is an answer. The `Err` refuses the whole of it; a pick that was not
/// `offered`, comes twice or is past `limit` is only left out.
pub fn parse_picks(text: &str, offered: &[String], limit: usize) -> Result<Picks, String> {
    let value: Value = serde_json::from_str(unfenced(text))
        .map_err(|_| "Response is not valid JSON".to_string())?;
    let items = match &value {
        Value::Object(map) if map.len() == 1 => match map.get("picks") {
            Some(Value::Array(items)) => items,
            _ => return Err(ONLY_PICKS.to_string()),
        },
        _ => return Err(ONLY_PICKS.to_string()),
    };
    // As in `parse_decisions`: a runaway answer must not fill the record.
    if items.len() > offered.len() * 2 {
        return Err(format!(
            "Response has {} picks for {} pairs",
            items.len(),
            offered.len()
        ));
    }
    let mut picks = Picks {
        ranked: Vec::new(),
        ignored: Vec::new(),
    };
    for item in items {
        let (Some(symbol), Some(reason), 2) = (
            item.get("symbol").and_then(Value::as_str),
            item.get("reason").and_then(Value::as_str),
            item.as_object().map_or(0, |map| map.len()),
        ) else {
            return Err(ONLY_PICKS.to_string());
        };
        let ignored = if !offered.iter().any(|s| s == symbol) {
            "not on the list"
        } else if picks.ranked.iter().any(|pick| pick.symbol == symbol) {
            "picked twice"
        } else if picks.ranked.len() >= limit {
            "more than asked for"
        } else {
            picks.ranked.push(Pick {
                symbol: symbol.to_string(),
                reason: reason.to_string(),
            });
            continue;
        };
        picks.ignored.push((symbol.to_string(), ignored));
    }
    Ok(picks)
}

const ONLY_PICKS: &str = "Response must be an object whose only key is a \"picks\" array of objects with exactly a \"symbol\" and a \"reason\"";

const ONLY_DECISIONS: &str = "Response must be an object whose only key is a \"decisions\" array";

fn checked_decision(value: &Value) -> Result<AiDecisionData, String> {
    let checked = crate::validate::check_ai_decision(value)?;
    serde_json::from_value(checked).map_err(|_| "Response is not valid JSON".to_string())
}

/// Bare JSON, or the body of one fence: anchored, optionally labelled json, case insensitive.
fn unfenced(text: &str) -> &str {
    let trimmed = js_trim(text);
    if let Some(body) = trimmed
        .strip_prefix("```")
        .and_then(|s| s.strip_suffix("```"))
    {
        let body = if body
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("json"))
        {
            &body[4..]
        } else {
            body
        };
        js_trim(body)
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hold(symbol: &str) -> Value {
        json!({"symbol":symbol,"action":"HOLD","orderType":"MARKET","entryPrice":null,
               "stopLoss":null,"takeProfit":null,"reason":"wait","confidence":0.5,
               "expiresAt":null})
    }
    fn pairs() -> Vec<String> {
        vec!["BTCUSDT".into(), "ETHUSDT".into()]
    }

    #[test]
    fn each_pair_gets_its_own_decision_in_the_agents_order() {
        let text = json!({"decisions":[hold("ETHUSDT"), hold("BTCUSDT")]}).to_string();
        let parsed = parse_decisions(&text, &pairs()).unwrap();
        assert_eq!(parsed[0].as_ref().unwrap().symbol, "BTCUSDT");
        assert_eq!(parsed[1].as_ref().unwrap().symbol, "ETHUSDT");
    }

    #[test]
    fn a_missing_duplicate_or_invalid_decision_fails_only_its_pair() {
        let mut bad = hold("ETHUSDT");
        bad["action"] = json!("BUY_EVERYTHING");
        let text = json!({"decisions":[hold("BTCUSDT"), bad, hold("SOLUSDT")]}).to_string();
        let parsed = parse_decisions(&text, &pairs()).unwrap();
        assert!(parsed[0].is_ok());
        assert!(parsed[1].is_err());

        let text = json!({"decisions":[hold("BTCUSDT"), hold("BTCUSDT"), hold("BTCUSDT")]});
        let parsed = parse_decisions(&text.to_string(), &pairs()).unwrap();
        assert_eq!(
            parsed[0].as_ref().unwrap_err(),
            "More than one decision for BTCUSDT"
        );
        assert_eq!(parsed[1].as_ref().unwrap_err(), "No decision for ETHUSDT");
    }

    fn picks(items: Value) -> String {
        json!({ "picks": items }).to_string()
    }
    fn pick(symbol: &str) -> Value {
        json!({"symbol": symbol, "reason": format!("{symbol} suits")})
    }

    #[test]
    fn picks_are_read_in_order() {
        let text = picks(json!([pick("ETHUSDT"), pick("BTCUSDT")]));
        for text in [text.clone(), format!("```json\n{text}\n```")] {
            let parsed = parse_picks(&text, &pairs(), 5).unwrap();
            let got: Vec<(&str, &str)> = parsed
                .ranked
                .iter()
                .map(|p| (p.symbol.as_str(), p.reason.as_str()))
                .collect();
            let want = [("ETHUSDT", "ETHUSDT suits"), ("BTCUSDT", "BTCUSDT suits")];
            assert_eq!(got, want);
            assert!(parsed.ignored.is_empty());
        }
        let none = parse_picks(&picks(json!([])), &pairs(), 5).unwrap();
        assert!(none.ranked.is_empty() && none.ignored.is_empty());
    }

    #[test]
    fn a_pick_that_cannot_be_used_is_left_out() {
        let offered: Vec<String> = ["A", "B", "C", "D"].map(String::from).to_vec();
        let text = picks(json!([
            pick("B"),
            pick("X"),
            pick("B"),
            pick("A"),
            pick("C"),
            pick("a")
        ]));
        let parsed = parse_picks(&text, &offered, 2).unwrap();
        let ranked: Vec<&str> = parsed.ranked.iter().map(|p| p.symbol.as_str()).collect();
        assert_eq!(ranked, ["B", "A"]);
        assert_eq!(
            parsed.ignored,
            [
                ("X".to_string(), "not on the list"),
                ("B".to_string(), "picked twice"),
                ("C".to_string(), "more than asked for"),
                ("a".to_string(), "not on the list"),
            ]
        );
    }

    #[test]
    fn anything_but_a_picks_array_is_refused_whole() {
        let mut extra = pick("ETHUSDT");
        extra["action"] = json!("LONG");
        for text in [
            json!([pick("BTCUSDT")]).to_string(),
            json!({"picks": [], "note": "x"}).to_string(),
            json!({"decisions": []}).to_string(),
            json!({"picks": {"BTCUSDT": "x"}}).to_string(),
            json!({"picks": null}).to_string(),
            picks(json!(["BTCUSDT"])),
            picks(json!([{"symbol": "BTCUSDT"}])),
            picks(json!([{"symbol": "BTCUSDT", "reason": 1}])),
            picks(json!([{"symbol": "BTCUSDT", "why": "x"}])),
            picks(json!([pick("BTCUSDT"), extra])),
        ] {
            let refused = parse_picks(&text, &pairs(), 5);
            assert_eq!(refused.unwrap_err(), ONLY_PICKS, "{text}");
        }
        assert_eq!(
            parse_picks("I pick BTCUSDT", &pairs(), 5).unwrap_err(),
            "Response is not valid JSON"
        );
        let many: Vec<Value> = (0..5).map(|_| pick("BTCUSDT")).collect();
        assert_eq!(
            parse_picks(&picks(json!(many)), &pairs(), 5).unwrap_err(),
            "Response has 5 picks for 2 pairs"
        );
    }

    #[test]
    fn anything_but_one_decisions_array_is_refused_whole() {
        for text in [
            json!([hold("BTCUSDT")]).to_string(),
            hold("BTCUSDT").to_string(),
            json!({"decisions":[hold("BTCUSDT")],"note":"x"}).to_string(),
            json!({"decisions":{"BTCUSDT":hold("BTCUSDT")}}).to_string(),
        ] {
            assert_eq!(
                parse_decisions(&text, &pairs()).unwrap_err(),
                ONLY_DECISIONS,
                "{text}"
            );
        }
        assert_eq!(
            parse_decisions("not json", &pairs()).unwrap_err(),
            "Response is not valid JSON"
        );
        let many: Vec<Value> = (0..5).map(|_| hold("SOLUSDT")).collect();
        let text = json!({ "decisions": many }).to_string();
        assert_eq!(
            parse_decisions(&text, &pairs()).unwrap_err(),
            "Response has 5 decisions for 2 pairs"
        );
        let fenced = format!("```json\n{}\n```", json!({"decisions":[hold("BTCUSDT")]}));
        assert!(parse_decisions(&fenced, &pairs()).unwrap()[0].is_ok());
    }
}
