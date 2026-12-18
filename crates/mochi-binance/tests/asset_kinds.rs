//! Which Binance rows are crypto, equities or commodities, from `contractType` and
//! `underlyingType`, as Binance listed them on 2026-12-17; forex, pre-market and unknown
//! underlyings are left out.

use std::collections::HashMap;

use mochi_binance::public::parse_instrument;
use mochi_domain::AssetKind;
use serde_json::json;

fn kind(symbol: &str, contract: &str, underlying: &str) -> Option<AssetKind> {
    let row = json!({
        "symbol": symbol, "status": "TRADING", "contractType": contract,
        "underlyingType": underlying, "quoteAsset": "USDT",
        "filters": [
            { "filterType": "PRICE_FILTER", "tickSize": "0.01" },
            { "filterType": "LOT_SIZE", "stepSize": "0.01", "minQty": "0.01" },
        ],
    });
    parse_instrument(&row, &HashMap::new()).map(|spec| spec.asset_kind)
}

#[test]
fn each_underlying_has_its_kind() {
    assert_eq!(
        kind("BTCUSDT", "PERPETUAL", "COIN"),
        Some(AssetKind::Crypto)
    );
    assert_eq!(
        kind("BTCDOMUSDT", "PERPETUAL", "INDEX"),
        Some(AssetKind::Crypto)
    );
    assert_eq!(
        kind("TSLAUSDT", "TRADIFI_PERPETUAL", "EQUITY"),
        Some(AssetKind::Equity)
    );
    assert_eq!(
        kind("ANTUSDT", "TRADIFI_PERPETUAL", "EQUITY"),
        Some(AssetKind::Equity)
    );
    assert_eq!(
        kind("TENCENTUSDT", "TRADIFI_PERPETUAL", "HK_EQUITY"),
        Some(AssetKind::Equity)
    );
    assert_eq!(
        kind("XAUUSDT", "TRADIFI_PERPETUAL", "COMMODITY"),
        Some(AssetKind::Commodity)
    );
}

#[test]
fn forex_pre_market_quarterlies_and_unknowns_are_left_out() {
    assert_eq!(kind("EURUSDUSDT", "TRADIFI_PERPETUAL", "FX"), None);
    assert_eq!(
        kind("ANTHROPICUSDT", "TRADIFI_PERPETUAL", "PREMARKET"),
        None
    );
    assert_eq!(kind("BTCUSDT", "CURRENT_QUARTER", "COIN"), None);
    assert_eq!(kind("NEWUSDT", "TRADIFI_PERPETUAL", "BOND"), None);
}
