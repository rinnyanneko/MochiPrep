# Exchange markets, part 2: replay sources

Spec: `docs/superpowers/specs/2026-12-17-exchange-markets-tradfi-design.md` (Part 2). Builds on part 1
(PR 62): `PaperAccount::market()`, per-market paper registries, per-exchange pair lists.

**Goal:** the replay plays recorded one-minute bars of any exchange the owner picks pairs from, several
exchanges on one clock, and a replay account trades only its own exchange's bars.

## Decisions

- A replay pair is a market: `{exchange, symbol}`. Saved bars, coverage, the chosen pairs and the
  tape are keyed by it. Everything saved before is OKX's (`exchange` defaults to `okx`).
- Migration 024 rebuilds `replay_bars` and `replay_coverage` with an `exchange` column in the key.
- `replay.pairs` holds `[{exchange, symbol}]`; the old `["BTCUSDT", ...]` reads as OKX.
- `ReplayMarketData` keeps one `PairTape` per market (`market: ExchangeId`); `step` returns each
  quote with its market, and `get_quote` / `get_candles` take the market.
- The step hands OKX quotes to `on_quote` and others to `on_market_quote`; quote events of other
  exchanges carry `exchange`, as live ones do. The web keeps exchange quotes per data source.
- A replay account may be made on Bybit or Binance (refused today). Its specs are the paper engine's
  registry of that market; the replay keeps the specs of its pairs there (and saved) while loaded.
- Downloads go through each exchange's feed: `history_bars`, paged by its manifest's
  `history_page`. Bybit: `/v5/market/kline` interval 1, 1000 a page, newest first, paged back by
  `end`. Binance: `/fapi/v1/klines` 1m, 1500 a page, oldest first, paged forward by `startTime`.
  Only closed bars are kept. `NO_HISTORY` goes from both plugins.
- The time estimate uses each exchange's own measured seconds per request; the dialog sums them.
- 20 pairs in all, every exchange together. Required pairs are found per account market.
- API: `pairs`, `requiredPairs` and `saved[].pairs` become `{exchange, symbol}` objects; load and
  estimate take them so. Replay candles and quotes take `?exchange=`.

## Tasks

1. Store: migration 024; `exchange` parameter on every replay bar function; tests for old rows.
2. Market crate: market-keyed tapes; tests that two markets with one symbol stay apart.
3. Plugins: Bybit and Binance `history_bars`, fakes serving one-minute klines, manifest pages,
   tests (paging, closed bars only, order, progress).
4. Runtime: replay pairs by market, per-exchange download and pace, specs kept for loaded pairs,
   quote dispatch per market, replay accounts on other exchanges, routes.
5. Web: replay dialog with an exchange picker; replay quotes, candles and pairs per exchange.
6. Docs, measured pace, full tests, e2e, review, PR.

## Review focus

- Old databases: saved OKX bars, coverage and chosen pairs load unchanged after the migration.
- Same symbol on two exchanges in one replay: separate bars, quotes, candles and fills.
- A replay account on Bybit after a restart with the Bybit plugin removed: shown, not stepped wrong.
- A download that fails half way on one exchange keeps what arrived on the others.
- Deleting saved bars of one stretch removes every exchange's bars in it, except the loaded ones.
