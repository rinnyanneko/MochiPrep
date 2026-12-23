//! The news pipeline's pure functions against `crates/golden/news.json`, which
//! `apps/server/golden/news.ts` recorded from Node over a corpus of hostile feed text, dates,
//! coin mentions and feed URLs. Every case is checked, and a failure names the input.
//!
//! Where Node's output held a lone surrogate the fixture has U+FFFD instead (`loneSurrogates`),
//! which is what this port writes; see the module docs of `mochi_market::news`.

use mochi_domain::{NewsItem, NewsSource};
use mochi_market::news::{
    default_news_sources, is_public_address, mentions_coin, parse_feed, parse_js_date,
    sanitize_headline, select_news, validate_feed_url,
};
use serde_json::Value;

fn golden() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../golden/news.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn cases<'a>(golden: &'a Value, key: &str) -> &'a [Value] {
    golden[key].as_array().unwrap()
}

#[test]
fn built_in_sources_match() {
    let golden = golden();
    let node: Vec<NewsSource> = serde_json::from_value(golden["builtIns"].clone()).unwrap();
    // Node had only the crypto feeds; the ones about the economy were added after them.
    let sources = default_news_sources();
    assert_eq!(sources[..node.len()], node);
    let economy: Vec<(&str, bool)> = sources[node.len()..]
        .iter()
        .map(|s| (s.name.as_str(), s.enabled))
        .collect();
    assert_eq!(
        economy,
        [
            ("Federal Reserve", true),
            ("CNBC Economy", true),
            ("European Central Bank", false),
            ("SEC", false),
        ]
    );
    for source in &sources {
        assert!(source.built_in, "{}", source.id);
        assert_eq!(validate_feed_url(&source.url), None, "{}", source.id);
    }
}

#[test]
fn sanitize_matches_node() {
    let golden = golden();
    let cases = cases(&golden, "sanitize");
    assert!(cases.len() > 20);
    let mut failures = Vec::new();
    for case in cases {
        let input = case["input"].as_str().unwrap();
        let output = sanitize_headline(input);
        if output != case["output"].as_str().unwrap() {
            failures.push(format!(
                "{input:?}: got {output:?}, Node {}",
                case["output"]
            ));
        }
        assert!(!output.contains(['<', '>']));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn parse_feed_matches_node() {
    let golden = golden();
    let cases = cases(&golden, "feeds");
    assert!(cases.len() > 40);
    let mut failures = Vec::new();
    for case in cases {
        let xml = case["xml"].as_str().unwrap();
        let source = case["source"].as_str().unwrap();
        let node: Vec<NewsItem> = serde_json::from_value(case["items"].clone()).unwrap();
        let rust = parse_feed(xml, source);
        if rust != node {
            failures.push(format!("{xml:?}\n  got  {rust:?}\n  Node {node:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // The corpus does reach the lone-surrogate cases.
    assert!(cases.iter().any(|c| c["loneSurrogates"] == true));
}

#[test]
fn date_parse_matches_v8() {
    let golden = golden();
    let cases = cases(&golden, "dates");
    assert!(cases.len() > 100);
    let mut failures = Vec::new();
    for case in cases {
        let text = case["text"].as_str().unwrap();
        let expected = case["ms"].as_i64();
        let parsed = parse_js_date(text);
        let local = case["local"].as_bool().unwrap();
        // A local-time date reads as UTC here; the fixture wrote Node's wall-clock reading.
        let ok = parsed.map(|d| d.ms) == expected
            && (expected.is_none() || parsed.is_some_and(|d| d.local == local));
        if !ok {
            failures.push(format!(
                "{text:?}: got {parsed:?}, Node {expected:?} local {local}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn select_news_matches_node() {
    let golden = golden();
    let select = &golden["select"];
    let now = select["now"].as_i64().unwrap();
    let items: Vec<NewsItem> = serde_json::from_value(select["items"].clone()).unwrap();
    for case in select["cases"].as_array().unwrap() {
        let base = case["base"].as_str().unwrap();
        let limit = case["limit"].as_u64().unwrap() as usize;
        let picked: Vec<String> = select_news(&items, base, now, limit)
            .into_iter()
            .map(|item| item.id)
            .collect();
        let node: Vec<String> = serde_json::from_value(case["picked"].clone()).unwrap();
        assert_eq!(picked, node, "{base} limit {limit}");
    }
}

#[test]
fn mentions_coin_matches_node() {
    let golden = golden();
    for case in cases(&golden, "mentions") {
        let title = case["title"].as_str().unwrap();
        let base = case["base"].as_str().unwrap();
        assert_eq!(
            mentions_coin(title, base),
            case["result"].as_bool().unwrap(),
            "{title:?} {base}"
        );
    }
}

#[test]
fn validate_feed_url_matches_node() {
    let golden = golden();
    let mut failures = Vec::new();
    for case in cases(&golden, "urls") {
        let url = case["url"].as_str().unwrap();
        let problem = validate_feed_url(url);
        if problem != case["problem"].as_str() {
            failures.push(format!(
                "{url:?}: got {problem:?}, Node {}",
                case["problem"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn public_addresses_match_node() {
    let golden = golden();
    let cases = cases(&golden, "addresses");
    assert!(cases.len() > 80);
    let mut failures = Vec::new();
    for case in cases {
        let text = case["address"].as_str().unwrap();
        let address: std::net::IpAddr = text.parse().unwrap();
        let public = is_public_address(address);
        if public != case["public"].as_bool().unwrap() {
            failures.push(format!("{text}: got {public}, Node {}", case["public"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // Both answers are in the corpus.
    assert!(cases.iter().any(|c| c["public"] == true));
    assert!(cases.iter().any(|c| c["public"] == false));
}

/// A 3 MB feed of empty blocks must parse in linear time: the refresh runs on a tokio worker,
/// and a quadratic scan would stall it (and every `/api/news` reader) for minutes.
#[test]
fn large_feeds_parse_in_linear_time() {
    for block in [
        "<item></item>",
        "<entry></entry>",
        "<item></item><entry></entry>",
    ] {
        let xml = block.repeat(3_000_000 / block.len());
        let started = std::time::Instant::now();
        assert!(parse_feed(&xml, "S").is_empty());
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "{block}: {elapsed:?}"
        );
    }
}

#[test]
fn repeated_unterminated_links_do_not_rescan_the_same_run() {
    let xml = format!(
        "<item><title>News</title><pubDate>2026-11-07T06:00:00Z</pubDate>{}</item>",
        "<link".repeat(20_000)
    );
    let started = std::time::Instant::now();
    let items = parse_feed(&xml, "S");
    assert_eq!(items.len(), 1);
    assert!(items[0].url.is_empty());
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
}

/// The pairs built in after the Node backend have no golden cases, but their news is usually
/// headlined by the coin's name rather than its ticker.
#[test]
fn later_built_in_pairs_match_by_coin_name() {
    for (title, base) in [
        ("Tron network fees fall again", "TRX"),
        ("Hyperliquid opens a new vault", "HYPE"),
        ("Zcash privacy upgrade ships", "ZEC"),
        ("Chainlink adds a price feed", "LINK"),
    ] {
        assert!(mentions_coin(title, base), "{title:?} {base}");
    }
    // Whole words only, as for the Node-era names.
    assert!(!mentions_coin("Electron app update", "TRX"));
}
