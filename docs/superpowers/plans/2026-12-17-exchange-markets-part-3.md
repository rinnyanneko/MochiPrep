# Exchange markets, part 3: TradFi pairs

**Spec:** `docs/superpowers/specs/2026-12-17-exchange-markets-tradfi-design.md`, Part 3.

**Goal:** stock, ETF and commodity USDT perpetuals can be added and traded on OKX, Bybit and
Binance, grouped apart from crypto, with the model told what kind of asset it trades.

## What the exchanges send (public data, 2026-12-17)

| Exchange | Crypto | Stocks and ETFs | Commodities | Left out |
|---|---|---|---|---|
| OKX `instCategory` | `1` | `3` (SPY, QQQ are `3` too) | `4` (XAU, XAG, CL, BZ, NG, XCU, XPT, XPD, H100) | any other; `ruleType` `pre_market` (OpenAI, Moonshot, Oura) |
| Bybit `symbolType` | empty, `innovation` | `stock`, `ETF` | `commodity` | `forex`, any other |
| Binance `contractType` / `underlyingType` | `PERPETUAL` (`COIN`, `INDEX`) | `TRADIFI_PERPETUAL` with `EQUITY`, `HK_EQUITY`, `KR_EQUITY`, `TW_EQUITY`, `CN_EQUITY` | `TRADIFI_PERPETUAL` / `COMMODITY` | `FX`, `PREMARKET` (Binance's ANTHROPICUSDT is still `PREMARKET`), any other |

Every such row fits the linear model already in use: USDT settled, contract value in the base,
ordinary lot and tick sizes.

## Calls made here

- OKX and Binance do not tell an ETF from a stock, so stocks and ETFs are one kind, `EQUITY`.
  The kinds are `CRYPTO`, `EQUITY` and `COMMODITY`.
- `InstrumentSpecification.assetKind` is left out for crypto, so every crypto spec, the golden
  fixtures' included, serializes as before; a missing field reads as crypto. The frozen OKX
  golden fixture still expects its TSLA row refused: its test leaves TradFi rows out with a note,
  and the fixture is not regenerated.
- Binance's `-4411` (TradFi agreement not signed) gets text saying to sign it on Binance.
  MochiPrep never signs it.

## Tasks

1. `mochi-domain`: `AssetKind` and the field; every spec literal sets it.
2. Parsers: `mochi-okx/src/instrument_parse.rs`, `mochi-bybit/src/public.rs parse_instrument`,
   `mochi-binance/src/public.rs`, each with tests for the table above.
3. `mochi-ai`: `MarketContext.asset_kind`; for equities and commodities the payload adds an
   `asset` entry that names the kind and says the home market can be closed while the contract
   trades. Crypto prompts are byte for byte unchanged. The agent cycle sets it from the spec.
4. `mochi-binance`: the `-4411` text.
5. Web: `assetKind` in the shared type; the pair pickers and the Settings pair list group
   crypto, stocks and ETFs, and commodities; all three catalogs.
6. Docs, then tests, review, PR into `dev`.
