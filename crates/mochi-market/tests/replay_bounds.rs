//! Guards on the tape's shape: a replay needs at least one playable bar after the warmup, and
//! the five columns of a tape always have one length.

use mochi_market::replay::ReplayMarketData;
use mochi_market::tape::{generate_tape, WARMUP_MINUTES};

#[test]
fn replay_needs_more_minutes_than_the_warmup() {
    for minutes in [0, 1, WARMUP_MINUTES - 1, WARMUP_MINUTES] {
        let error = ReplayMarketData::new(Some(minutes)).err().unwrap();
        assert_eq!(
            error.to_string(),
            format!("A replay tape needs more than {WARMUP_MINUTES} minutes, got {minutes}")
        );
    }

    let mut short = ReplayMarketData::new(Some(WARMUP_MINUTES + 2)).unwrap();
    assert_eq!(short.position(), WARMUP_MINUTES);
    assert!(!short.at_end());
    assert_eq!(short.step().len(), mochi_domain::DEFAULT_SYMBOLS.len());
    assert!(short.at_end());
    assert!(short.step().is_empty());

    assert!(ReplayMarketData::new(None).is_ok());
}

#[test]
fn tape_columns_share_one_length() {
    let tape = generate_tape("BTCUSDT", 100).unwrap();
    assert_eq!(tape.len(), 100);
    for column in [
        tape.open(),
        tape.high(),
        tape.low(),
        tape.close(),
        tape.volume(),
    ] {
        assert_eq!(column.len(), tape.len());
    }
}

#[test]
fn a_replay_of_some_pairs_steps_only_those() {
    let pairs = ["BTCUSDT", "ETHUSDT", "SOLUSDT"];
    let mut replay = ReplayMarketData::with_symbols(Some(WARMUP_MINUTES + 2), &pairs).unwrap();
    assert_eq!(replay.symbols(), pairs);
    let symbols: Vec<_> = replay
        .step()
        .into_iter()
        .map(|quote| quote.symbol)
        .collect();
    assert_eq!(symbols, pairs);
    assert!(replay.get_quote("BNBUSDT").is_none());
}

/// One symbol on two exchanges is two pairs: each keeps its own bars, quotes and candles.
#[test]
fn the_same_symbol_on_two_markets_stays_apart() {
    use mochi_domain::{ExchangeId, Timeframe};
    use mochi_market::replay::PairTape;
    use mochi_market::tape::generate_tape;
    let minutes = WARMUP_MINUTES + 5;
    let okx = generate_tape("BTCUSDT", minutes).unwrap();
    // Bybit's "BTCUSDT" is given ETH's bars, so a mix-up would show.
    let other = generate_tape("ETHUSDT", minutes).unwrap();
    let eth_close = other.close().to_vec();
    let bybit = ExchangeId::new("bybit").unwrap();
    let tapes = vec![
        PairTape {
            market: ExchangeId::okx(),
            symbol: "BTCUSDT".into(),
            price_tick: "0.1".into(),
            tape: okx,
        },
        PairTape {
            market: bybit.clone(),
            symbol: "BTCUSDT".into(),
            price_tick: "0.01".into(),
            tape: other,
        },
    ];
    let mut replay = ReplayMarketData::from_tapes(tapes).unwrap();
    let stepped = replay.step_markets();
    assert_eq!(stepped.len(), 2);
    assert_eq!(stepped[0].0, ExchangeId::okx());
    assert_eq!(stepped[1].0, bybit);
    let (a, b) = (
        replay.get_quote("BTCUSDT").unwrap(),
        replay.get_quote_on(&bybit, "BTCUSDT").unwrap(),
    );
    assert_ne!(a.last, b.last);
    assert_eq!(stepped[1].1.last, b.last);
    let candles = replay.get_candles_on(&bybit, "BTCUSDT", Timeframe::M1, 3);
    assert_eq!(candles.last().unwrap().close, eth_close[replay.position()]);
    assert!(replay.has_on(&bybit, "BTCUSDT"));
    assert!(!replay.has_on(&bybit, "ETHUSDT"));
    assert_eq!(
        replay.markets(),
        [
            (ExchangeId::okx(), "BTCUSDT".to_string()),
            (bybit, "BTCUSDT".to_string())
        ]
    );
}
