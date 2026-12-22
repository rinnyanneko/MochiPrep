//! Which Bybit linear rows are crypto, stocks and ETFs, or commodities, from `symbolType`, as
//! Bybit listed them on 2026-12-17; forex and unknown types are left out.

use mochi_bybit::public::parse_instrument;
use mochi_domain::AssetKind;
use serde_json::{json, Value};

fn row(symbol: &str, symbol_type: Option<&str>) -> Value {
    let mut row = json!({
        "symbol": symbol, "status": "Trading", "contractType": "LinearPerpetual",
        "settleCoin": "USDT", "quoteCoin": "USDT",
        "lotSizeFilter": { "qtyStep": "0.01", "minOrderQty": "0.01" },
        "priceFilter": { "tickSize": "0.01" },
        "leverageFilter": { "maxLeverage": "100.00" },
        "fundingInterval": 480,
    });
    if let Some(t) = symbol_type {
        row["symbolType"] = json!(t);
    }
    row
}

fn kind(symbol: &str, symbol_type: Option<&str>) -> Option<AssetKind> {
    parse_instrument(&row(symbol, symbol_type)).map(|spec| spec.asset_kind)
}

#[test]
fn each_symbol_type_has_its_kind() {
    assert_eq!(kind("BTCUSDT", Some("")), Some(AssetKind::Crypto));
    assert_eq!(kind("BTCUSDT", None), Some(AssetKind::Crypto));
    assert_eq!(kind("NEWUSDT", Some("innovation")), Some(AssetKind::Crypto));
    assert_eq!(kind("TSLAUSDT", Some("stock")), Some(AssetKind::Equity));
    assert_eq!(kind("ANTUSDT", Some("stock")), Some(AssetKind::Equity));
    assert_eq!(kind("SPYUSDT", Some("ETF")), Some(AssetKind::Equity));
    assert_eq!(
        kind("XAUUSDT", Some("commodity")),
        Some(AssetKind::Commodity)
    );
}

#[test]
fn forex_and_unknown_types_are_left_out() {
    assert_eq!(kind("EURUSDUSDT", Some("forex")), None);
    assert_eq!(kind("NEWUSDT", Some("bond")), None);
}
