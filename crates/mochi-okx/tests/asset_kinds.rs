//! Which OKX SWAP rows are crypto, stocks and ETFs, or commodities, from `instCategory`, as OKX
//! listed them on 2026-12-17; pre-market and unknown categories are left out.

use mochi_domain::AssetKind;
use mochi_okx::instrument_parse::parse_okx_instrument;
use serde_json::{json, Value};

fn row(base: &str, category: &str, rule: &str) -> Value {
    json!({
        "instId": format!("{base}-USDT-SWAP"), "settleCcy": "USDT", "ctType": "linear",
        "state": "live", "ruleType": rule, "instCategory": category, "ctValCcy": base,
        "ctVal": "1", "lotSz": "0.01", "minSz": "0.01", "tickSz": "0.01", "lever": "50",
    })
}

fn kind(base: &str, category: &str, rule: &str) -> Option<AssetKind> {
    parse_okx_instrument(&row(base, category, rule))
        .unwrap()
        .map(|spec| spec.asset_kind)
}

#[test]
fn each_category_has_its_kind() {
    assert_eq!(kind("BTC", "1", "normal"), Some(AssetKind::Crypto));
    assert_eq!(kind("TSLA", "3", "normal"), Some(AssetKind::Equity));
    // OKX lists ETFs in the stock category.
    assert_eq!(kind("SPY", "3", "normal"), Some(AssetKind::Equity));
    assert_eq!(kind("ANTHROPIC", "3", "normal"), Some(AssetKind::Equity));
    assert_eq!(kind("XAU", "4", "normal"), Some(AssetKind::Commodity));
}

#[test]
fn pre_market_and_unknown_categories_are_left_out() {
    assert_eq!(kind("OPENAI", "3", "pre_market"), None);
    assert_eq!(kind("EUR", "2", "normal"), None);
    assert_eq!(kind("NEW", "9", "normal"), None);
}

#[test]
fn a_stock_spec_is_the_same_linear_contract_with_its_kind() {
    let spec = parse_okx_instrument(&row("TSLA", "3", "normal"))
        .unwrap()
        .unwrap();
    assert_eq!(spec.symbol, "TSLAUSDT");
    assert_eq!(spec.market_type, "CRYPTO_PERP");
    assert_eq!(spec.quantity_step, "0.01");
    let json = serde_json::to_value(&spec).unwrap();
    assert_eq!(json["assetKind"], "EQUITY");
    // Crypto specs read as they did before kinds existed.
    let btc = parse_okx_instrument(&row("BTC", "1", "normal"))
        .unwrap()
        .unwrap();
    assert!(serde_json::to_value(&btc)
        .unwrap()
        .get("assetKind")
        .is_none());
}
