//! Which pairs of an exchange a scan shows the model, and what the model's picks change. Pure, so
//! every rule is tested without a runtime.

use std::cmp::Ordering;
use std::collections::HashMap;

use mochi_decimal::Dec;
use mochi_domain::MarketSummary;
use serde::Serialize;

use crate::agent_parse::Pick;

/// USDT traded in 24 hours. The paper engine's slippage is a fixed estimate, which is most wrong
/// where little trades.
const MIN_TURNOVER: &str = "10000000";
/// Of the mid price: 0.05%.
const MAX_SPREAD: &str = "0.0005";
const DAY_MS: i64 = 86_400_000;
const MIN_LISTED_DAYS: i64 = 30;
/// The most traded pairs shown, then those of the rest that moved the most.
const MOST_TRADED: usize = 15;
const WIDEST: usize = 10;

/// A pair the model may pick. Percentages have two decimals; `turnover_24h` is whole USDT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runtime) struct Candidate {
    pub symbol: String,
    pub last: String,
    pub spread_pct: String,
    pub change_24h_pct: String,
    pub range_24h_pct: String,
    pub turnover_24h: String,
    pub listed_days: i64,
}

pub(super) struct Shortlist {
    /// How many pairs the exchange answered with, and how many of them passed the filter.
    pub market: usize,
    pub passed: usize,
    pub pairs: Vec<Candidate>,
}

struct Passed {
    candidate: Candidate,
    turnover: Dec,
    range: Dec,
}

/// `None`: the row fails a rule, or does not say what a rule needs.
fn check(row: &MarketSummary, now: i64) -> Option<Passed> {
    let price = |text: &str| {
        Dec::parse(text)
            .ok()
            .filter(|n| !n.is_zero() && !n.is_negative())
    };
    let number = |text: &str| Dec::parse(text).expect("a constant");
    let (last, open) = (price(&row.last)?, price(&row.open_24h)?);
    let (bid, ask) = (price(&row.bid)?, price(&row.ask)?);
    let (high, low) = (price(&row.high_24h)?, price(&row.low_24h)?);
    let turnover = price(&row.turnover_24h)?;
    if ask.lt(&bid) || high.lt(&low) || turnover.lt(&number(MIN_TURNOVER)) {
        return None;
    }
    let mid = bid.add(&ask).div(&number("2")).ok()?;
    let spread = ask.sub(&bid).div(&mid).ok()?;
    if spread.gt(&number(MAX_SPREAD)) {
        return None;
    }
    let listed_days = now.checked_sub(row.listed_at?)?.div_euclid(DAY_MS);
    if listed_days < MIN_LISTED_DAYS {
        return None;
    }
    let range = high.sub(&low).div(&open).ok()?;
    let percent = |part: &Dec| part.mul(&number("100")).to_fixed_dp(2);
    Some(Passed {
        candidate: Candidate {
            symbol: row.symbol.clone(),
            last: row.last.clone(),
            spread_pct: percent(&spread),
            change_24h_pct: percent(&last.sub(&open).div(&open).ok()?),
            range_24h_pct: percent(&range),
            turnover_24h: turnover.to_fixed_dp(0),
            listed_days,
        },
        turnover,
        range,
    })
}

/// `allowed`: what the rows cannot tell (crypto, tradable now, not excluded, no conflict).
pub(super) fn shortlist(
    rows: &[MarketSummary],
    current: &[String],
    now: i64,
    allowed: impl Fn(&str) -> bool,
) -> Shortlist {
    let mut times: HashMap<&str, usize> = HashMap::new();
    for row in rows {
        *times.entry(&row.symbol).or_default() += 1;
    }
    // Two rows for one pair: neither is trusted.
    let mut rest: Vec<Passed> = rows
        .iter()
        .filter(|row| times[row.symbol.as_str()] == 1 && allowed(&row.symbol))
        .filter_map(|row| check(row, now))
        .collect();
    let passed = rest.len();
    let sort = |rows: &mut Vec<Passed>, by: fn(&Passed) -> &Dec| {
        rows.sort_by(|a, b| match by(b).cmp_value(by(a)) {
            Ordering::Equal => a.candidate.symbol.cmp(&b.candidate.symbol),
            other => other,
        });
    };
    sort(&mut rest, |row| &row.turnover);
    let mut pairs: Vec<Passed> = rest.drain(..passed.min(MOST_TRADED)).collect();
    sort(&mut rest, |row| &row.range);
    pairs.extend(rest.drain(..rest.len().min(WIDEST)));
    // Shown whatever its rank, or the model could not keep it.
    pairs.extend(
        rest.into_iter()
            .filter(|row| current.contains(&row.candidate.symbol)),
    );
    Shortlist {
        market: rows.len(),
        passed,
        pairs: pairs.into_iter().map(|row| row.candidate).collect(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum Change {
    Added,
    Kept,
    /// Held, so it stays until it is flat; nothing new opens on it.
    Leaving,
    Dropped,
    /// Picked, and not used.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct PairChange {
    pub symbol: String,
    pub change: Change,
    pub reason: String,
}

#[derive(Debug, Default)]
pub(super) struct Settled {
    pub symbols: Vec<String>,
    pub leaving: Vec<String>,
    pub changes: Vec<PairChange>,
}

/// The reason of a pair the model could have kept. The scan knows better about one it left out.
pub(super) const NOT_PICKED: &str = "Not picked";

/// The agent's pairs after a scan: what it holds stays, and the picks fill the slots left, best
/// first. `take` is asked for each pick about to be used, held ones included: `Err` is why it
/// cannot be, and the next pick is tried.
pub(super) fn settle(
    current: &[String],
    held: &[String],
    ranked: &[Pick],
    max: usize,
    mut take: impl FnMut(&str) -> Result<(), String>,
) -> Settled {
    let mut settled = Settled {
        symbols: held.to_vec(),
        ..Settled::default()
    };
    let mut change = |symbol: &str, change: Change, reason: &str| {
        settled.changes.push(PairChange {
            symbol: symbol.into(),
            change,
            reason: reason.into(),
        });
    };
    let mut decided: Vec<&str> = Vec::new();
    for pick in ranked {
        let symbol = pick.symbol.as_str();
        let (is_held, is_current) = (held.contains(&pick.symbol), current.contains(&pick.symbol));
        if !is_held && settled.symbols.len() >= max {
            if is_current {
                decided.push(symbol);
                change(
                    symbol,
                    Change::Dropped,
                    "The picks before it filled the maximum",
                );
            }
            continue;
        }
        decided.push(symbol);
        match take(symbol) {
            Ok(()) => {
                if !is_held {
                    settled.symbols.push(pick.symbol.clone());
                }
                let kind = if is_current {
                    Change::Kept
                } else {
                    Change::Added
                };
                change(symbol, kind, &pick.reason);
            }
            Err(why) => {
                let kind = match (is_held, is_current) {
                    (true, _) => Change::Leaving,
                    (_, true) => Change::Dropped,
                    _ => Change::Skipped,
                };
                change(symbol, kind, &why);
            }
        }
    }
    for symbol in current {
        if !decided.contains(&symbol.as_str()) {
            let kind = if held.contains(symbol) {
                Change::Leaving
            } else {
                Change::Dropped
            };
            change(symbol, kind, NOT_PICKED);
        }
    }
    settled.leaving = held
        .iter()
        .filter(|symbol| {
            settled
                .changes
                .iter()
                .any(|c| c.symbol == **symbol && c.change == Change::Leaving)
        })
        .cloned()
        .collect();
    settled
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    /// Passes every rule, the listing age to the millisecond.
    fn row(symbol: &str) -> MarketSummary {
        MarketSummary {
            symbol: symbol.into(),
            last: "100".into(),
            bid: "99.99".into(),
            ask: "100.01".into(),
            open_24h: "95".into(),
            high_24h: "110".into(),
            low_24h: "90".into(),
            turnover_24h: "10000000".into(),
            listed_at: Some(NOW - 30 * DAY_MS),
        }
    }

    fn look(rows: &[MarketSummary]) -> Shortlist {
        shortlist(rows, &[], NOW, |_| true)
    }

    #[test]
    fn percentages_are_two_decimals() {
        let looked = look(&[row("AUSDT")]);
        assert_eq!((looked.market, looked.passed), (1, 1));
        assert_eq!(
            looked.pairs,
            [Candidate {
                symbol: "AUSDT".into(),
                last: "100".into(),
                spread_pct: "0.02".into(),
                change_24h_pct: "5.26".into(),
                range_24h_pct: "21.05".into(),
                turnover_24h: "10000000".into(),
                listed_days: 30,
            }]
        );
    }

    #[test]
    fn each_rule_alone_leaves_a_pair_out() {
        type Edit = fn(&mut MarketSummary);
        let edits: [(&str, Edit); 12] = [
            ("little traded", |r| r.turnover_24h = "9999999.99".into()),
            ("wide spread", |r| r.ask = "100.05".into()),
            ("new", |r| r.listed_at = r.listed_at.map(|at| at + 1)),
            ("listed in the future", |r| r.listed_at = Some(NOW + 1)),
            ("no listing time", |r| r.listed_at = None),
            ("last is no number", |r| r.last = "".into()),
            ("bid is no number", |r| r.bid = "abc".into()),
            ("open is zero", |r| r.open_24h = "0".into()),
            ("low is negative", |r| r.low_24h = "-1".into()),
            ("high is no number", |r| r.high_24h = "NaN".into()),
            ("bid over ask", |r| r.bid = "100.02".into()),
            ("low over high", |r| r.low_24h = "111".into()),
        ];
        for (name, edit) in edits {
            let mut changed = row("AUSDT");
            edit(&mut changed);
            let looked = look(&[changed, row("BUSDT")]);
            assert_eq!((looked.market, looked.passed), (2, 1), "{name}");
            assert_eq!(looked.pairs[0].symbol, "BUSDT", "{name}");
        }
        let looked = shortlist(&[row("AUSDT"), row("BUSDT")], &[], NOW, |s| s != "AUSDT");
        assert_eq!(looked.pairs[0].symbol, "BUSDT");
        assert_eq!((looked.market, looked.passed), (2, 1));
        // Two rows for one pair: neither is used, whatever they say.
        let mut second = row("AUSDT");
        second.last = "101".into();
        let looked = look(&[row("AUSDT"), row("BUSDT"), second]);
        assert_eq!(looked.pairs.len(), 1);
        assert_eq!(looked.pairs[0].symbol, "BUSDT");
    }

    /// 40 pairs, P00 the most traded. The range grows with the number, so past the 15 most traded
    /// the widest are P39 down to P30.
    fn forty() -> Vec<MarketSummary> {
        (0..40)
            .rev()
            .map(|i| {
                let mut row = row(&format!("P{i:02}USDT"));
                row.turnover_24h = (90_000_000 - i * 1_000_000).to_string();
                row.high_24h = (110 + i).to_string();
                row
            })
            .collect()
    }

    #[test]
    fn the_shortlist_is_the_most_traded_then_the_widest() {
        let looked = look(&forty());
        assert_eq!((looked.market, looked.passed), (40, 40));
        let wanted: Vec<String> = (0..15)
            .chain((30..40).rev())
            .map(|i| format!("P{i:02}USDT"))
            .collect();
        let got: Vec<String> = looked.pairs.into_iter().map(|p| p.symbol).collect();
        assert_eq!(got, wanted);
        // All the same: by symbol.
        let mut rows: Vec<MarketSummary> = forty().iter().map(|r| row(&r.symbol)).collect();
        rows.reverse();
        rows.rotate_left(7);
        let got = look(&rows).pairs;
        assert_eq!(got.len(), 25);
        for (i, pair) in got.iter().enumerate() {
            assert_eq!(pair.symbol, format!("P{i:02}USDT"));
        }
    }

    #[test]
    fn a_current_pair_that_passes_is_always_shown() {
        let mut rows = forty();
        // Last by turnover and by range.
        for row in &mut rows {
            if row.symbol == "P20USDT" {
                row.turnover_24h = "10000000".into();
                row.high_24h = "100".into();
            }
            if row.symbol == "P21USDT" {
                row.ask = "101".into();
            }
        }
        let current = ["P20USDT".to_string(), "P21USDT".into(), "P01USDT".into()];
        let looked = shortlist(&rows, &current, NOW, |_| true);
        assert_eq!((looked.passed, looked.pairs.len()), (39, 26));
        assert_eq!(looked.pairs[25].symbol, "P20USDT");
        let first = |s: &str| looked.pairs.iter().filter(|p| p.symbol == s).count();
        assert_eq!((first("P01USDT"), first("P21USDT")), (1, 0));
    }

    fn list(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn picks_fill_the_slots_that_are_free() {
        // current, held, picks, refused by `take`, max | symbols, leaving
        let cases = [
            ("A B", "", "C D E", "", 2, "C D", ""),
            ("A B", "", "B C", "", 2, "B C", ""),
            ("A B", "A", "C D", "", 2, "A C", "A"),
            ("A B", "A", "A C", "", 2, "A C", ""),
            ("A B", "A", "C D A", "", 2, "A C", ""),
            ("A B", "A", "A C", "A", 2, "A C", "A"),
            ("", "", "C D E", "C", 2, "D E", ""),
            ("", "", "C D", "C D", 2, "", ""),
            ("A B", "", "", "", 2, "", ""),
            ("A B C", "A B", "D", "", 1, "A B", "A B"),
        ];
        for (current, held, picks, refused, max, symbols, leaving) in cases {
            let name = format!("{current} | {held} | {picks} | {refused}");
            let ranked: Vec<Pick> = list(picks)
                .into_iter()
                .map(|symbol| Pick {
                    reason: format!("{symbol} suits"),
                    symbol,
                })
                .collect();
            let (current, refused) = (list(current), list(refused));
            let settled = settle(&current, &list(held), &ranked, max, |symbol| {
                let bad = refused.iter().any(|s| s == symbol);
                bad.then(|| format!("{symbol} is taken"))
                    .map_or(Ok(()), Err)
            });
            assert_eq!(settled.symbols, list(symbols), "{name}");
            assert_eq!(settled.leaving, list(leaving), "{name}");
            for symbol in current.iter().chain(&refused).chain(&settled.symbols) {
                let of: Vec<&PairChange> = settled
                    .changes
                    .iter()
                    .filter(|c| c.symbol == *symbol)
                    .collect();
                assert_eq!(of.len(), 1, "{name}: {symbol}");
                if refused.contains(symbol) {
                    assert_eq!(of[0].reason, format!("{symbol} is taken"), "{name}");
                }
                assert_eq!(
                    matches!(of[0].change, Change::Added | Change::Kept | Change::Leaving),
                    settled.symbols.contains(symbol),
                    "{name}: {symbol}"
                );
            }
        }
    }

    #[test]
    fn every_change_says_why() {
        let pick = |symbol: &str| Pick {
            symbol: symbol.into(),
            reason: format!("{symbol} suits"),
        };
        let settled = settle(
            &list("A B C D"),
            &list("A"),
            &[pick("X"), pick("B"), pick("Y"), pick("C"), pick("Z")],
            3,
            |symbol| match symbol {
                "X" => Err("Trend agent already trades it".into()),
                _ => Ok(()),
            },
        );
        let got: Vec<(&str, Change, &str)> = settled
            .changes
            .iter()
            .map(|c| (c.symbol.as_str(), c.change, c.reason.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("X", Change::Skipped, "Trend agent already trades it"),
                ("B", Change::Kept, "B suits"),
                ("Y", Change::Added, "Y suits"),
                (
                    "C",
                    Change::Dropped,
                    "The picks before it filled the maximum"
                ),
                ("A", Change::Leaving, "Not picked"),
                ("D", Change::Dropped, "Not picked"),
            ]
        );
    }
}
