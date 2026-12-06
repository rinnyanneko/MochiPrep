use std::collections::HashMap;

use crate::accounting::ExchangeId;
use crate::instruments::{default_instrument, InstrumentSpecification, DEFAULT_SYMBOLS};

/// The instruments known to this process. TypeScript keeps them in a global; here the owner
/// passes the registry explicitly, so tests and accounts cannot leak instruments into each other.
#[derive(Debug, Clone)]
pub struct Instruments {
    by_symbol: HashMap<String, InstrumentSpecification>,
    /// The pairs that cannot be removed, because the replay tape has them.
    builtin: Vec<&'static str>,
}

impl Instruments {
    pub fn with_defaults() -> Self {
        Self::with_builtin(&DEFAULT_SYMBOLS)
    }

    /// Only some of the default pairs built in. Tests that replay recordings from the Node
    /// backend, which shipped three pairs, use this to see the registry Node had.
    pub fn with_builtin(symbols: &[&'static str]) -> Self {
        let by_symbol = symbols
            .iter()
            .map(|&symbol| {
                let spec = default_instrument(symbol).expect("a built-in pair is a default pair");
                (spec.symbol.clone(), spec)
            })
            .collect();
        Self {
            by_symbol,
            builtin: symbols.to_vec(),
        }
    }

    /// No pairs and nothing built in: a new exchange's registry before its contracts are read.
    pub fn empty() -> Self {
        Self::with_builtin(&[])
    }

    pub fn get(&self, symbol: &str) -> Option<&InstrumentSpecification> {
        self.by_symbol.get(symbol)
    }

    /// Every spec, in no particular order.
    pub fn specs(&self) -> impl Iterator<Item = &InstrumentSpecification> {
        self.by_symbol.values()
    }

    /// Adds an instrument read from OKX, or replaces one with the same symbol.
    pub fn register(&mut self, spec: InstrumentSpecification) {
        self.by_symbol.insert(spec.symbol.clone(), spec);
    }

    /// Built-in pairs are always available (the replay tape only has those), so they stay.
    pub fn unregister(&mut self, symbol: &str) {
        if !self.builtin.contains(&symbol) {
            self.by_symbol.remove(symbol);
        }
    }
}

/// One registry per exchange, because each exchange supplies its own contract specs. OKX is the
/// only one with built-in pairs; any other starts empty and is filled from its own contract list.
#[derive(Debug, Clone)]
pub struct ExchangeInstruments {
    okx_id: ExchangeId,
    okx: Instruments,
    others: HashMap<ExchangeId, Instruments>,
}

impl ExchangeInstruments {
    pub fn with_okx_defaults() -> Self {
        Self::with_okx(Instruments::with_defaults())
    }

    /// For a replay that has only some of the default pairs built in.
    pub fn with_okx(okx: Instruments) -> Self {
        Self {
            okx_id: ExchangeId::okx(),
            okx,
            others: HashMap::new(),
        }
    }

    pub fn okx(&self) -> &Instruments {
        &self.okx
    }

    pub fn for_exchange(&self, exchange: &ExchangeId) -> Option<&Instruments> {
        if *exchange == self.okx_id {
            Some(&self.okx)
        } else {
            self.others.get(exchange)
        }
    }

    /// An exchange seen for the first time gets an empty registry.
    pub fn for_exchange_mut(&mut self, exchange: &ExchangeId) -> &mut Instruments {
        if *exchange == self.okx_id {
            &mut self.okx
        } else {
            self.others
                .entry(exchange.clone())
                .or_insert_with(Instruments::empty)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_replaces_a_default_spec() {
        let mut instruments = Instruments::with_defaults();
        let mut btc = instruments.get("BTCUSDT").unwrap().clone();
        assert_ne!(btc.max_leverage, 20);
        btc.max_leverage = 20;
        instruments.register(btc.clone());
        assert_eq!(instruments.get("BTCUSDT"), Some(&btc));
        // Replacing a default does not make it removable.
        instruments.unregister("BTCUSDT");
        assert_eq!(instruments.get("BTCUSDT"), Some(&btc));
    }

    #[test]
    fn register_adds_and_unregister_removes_a_new_symbol() {
        let mut instruments = Instruments::with_defaults();
        let mut ada = instruments.get("SOLUSDT").unwrap().clone();
        ada.symbol = "ADAUSDT".into();
        instruments.register(ada.clone());
        assert_eq!(instruments.get("ADAUSDT"), Some(&ada));
        instruments.unregister("ADAUSDT");
        assert_eq!(instruments.get("ADAUSDT"), None);
    }

    #[test]
    fn okx_registry_is_todays_defaults() {
        let all = ExchangeInstruments::with_okx_defaults();
        let defaults = Instruments::with_defaults();
        for symbol in DEFAULT_SYMBOLS {
            assert_eq!(all.okx().get(symbol), defaults.get(symbol));
            assert_eq!(
                all.for_exchange(&ExchangeId::okx()).unwrap().get(symbol),
                defaults.get(symbol)
            );
        }
    }

    #[test]
    fn other_exchange_starts_empty() {
        let mut all = ExchangeInstruments::with_okx_defaults();
        let other = ExchangeId::new("bybit").unwrap();
        assert!(all.for_exchange(&other).is_none());
        assert!(all.for_exchange_mut(&other).get("BTCUSDT").is_none());
        assert!(all.for_exchange(&other).is_some());
    }

    #[test]
    fn registering_on_one_exchange_leaves_others() {
        let mut all = ExchangeInstruments::with_okx_defaults();
        let other = ExchangeId::new("bybit").unwrap();
        let mut ada = all.okx().get("SOLUSDT").unwrap().clone();
        ada.symbol = "ADAUSDT".into();
        all.for_exchange_mut(&other).register(ada.clone());
        assert_eq!(all.for_exchange(&other).unwrap().get("ADAUSDT"), Some(&ada));
        assert_eq!(all.okx().get("ADAUSDT"), None);
        all.for_exchange_mut(&ExchangeId::okx())
            .unregister("SOLUSDT");
        assert!(all.okx().get("SOLUSDT").is_some());
        assert_eq!(all.for_exchange(&other).unwrap().get("SOLUSDT"), None);
    }
}
