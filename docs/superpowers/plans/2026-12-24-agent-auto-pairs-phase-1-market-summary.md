# Agent auto pairs, phase 1 (market summary) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The core can ask an exchange plugin for one row per tradable USDT perpetual (prices, 24-hour range and turnover, listing time), on OKX, Bybit and Binance, without any key.

**Architecture:** A new optional protocol request, `market_summary`, declared by the manifest. The SDK's public feed answers it from a new `FeedProtocol` method and caches it for a minute; each exchange's crate turns its own public answers into rows. In the core it is one more `LiveFeed` call, refused before anything is sent when the plugin does not declare it. Nothing uses it yet: phase 2 (the scan) and phase 3 (form, list and documents) get their own plans once this is merged.

**Tech Stack:** Rust (tokio, serde, schemars), `mochi_decimal::Dec`.

**Spec:** `docs/superpowers/specs/2026-12-24-agent-auto-pairs-design.md`, section "The plugins"

## Global Constraints

- `PROTOCOL_VERSION` stays 1. `feed.market_summary` defaults to `false` and is left out when false, so an older plugin and an older core both keep working.
- Prices and turnover are decimal strings, computed with `mochi_decimal::Dec`, never `f64`. Turnover is in USDT.
- Never guess: a row with a missing or unusable price, or a missing turnover, is left out. A missing listing time stays missing.
- One bad row never fails the whole answer. A failed request does.
- Public requests only. No key, no signed call.
- Cached for 60 seconds in the plugin. Agents that ask at the same time share one read. A failure is not cached.
- Plugin versions do not change: the tests hold them equal to the workspace version.
- Comments explain why. Backend text is English.
- PR goes to `dev`, from `claude/agent-auto-pairs`. CodeRabbit runs locally before the push, and the publishing GitHub login must be `rinnyanneko`.

## Request costs, checked on 2026-12-24

| | Requests per answer | Cost |
| --- | --- | --- |
| OKX | `market/tickers`, `public/instruments` | tickers: 20 per 2 s per IP (OKX's docs) |
| Bybit | `market/tickers`, `market/instruments-info` (paged) | 600 per 5 s per IP over everything (Bybit's docs) |
| Binance | `ticker/24hr`, `ticker/bookTicker`, `exchangeInfo`, `fundingInfo` | weight 40, 5, 1 and 0 of 2,400 a minute (measured from `x-mbx-used-weight-1m`) |

At most once a minute, all three are far inside the limits.

## Review Focus

- An illiquid pair has an empty bid or ask: that pair is left out and the rest are answered. (Tasks 1 to 4)
- The installed plugin is older than this version: the core says to update it and sends nothing. (Task 5)
- Bybit's contract list spans two pages: a pair on the second still has its listing time. (Task 3)
- Two agents ask at the same moment: the exchange is read once. (Task 1)
- The exchange lists a pair in its tickers that MochiPrep does not trade (dated futures, forex, pre-market): it is not in the answer. (Tasks 2 to 4)

---

### Task 1: The request, the row and the SDK

**Files:**
- Modify: `crates/mochi-domain/src/market.rs`, `crates/mochi-domain/src/lib.rs` (export)
- Modify: `crates/mochi-plugin-protocol/src/messages.rs` (`Request`), `crates/mochi-plugin-protocol/src/manifest.rs` (`FeedInfo`)
- Modify: `crates/mochi-plugin-sdk/src/feed.rs`, `crates/mochi-plugin-sdk/src/serve.rs`, `crates/mochi-plugin-sdk/Cargo.toml` (add `mochi-decimal`), `Cargo.lock`
- Modify: `docs/plugin-protocol.schema.json` (generated), `docs/PLUGIN_PROTOCOL.md`
- Test: `crates/mochi-plugin-protocol/tests/wire.rs`, the test module in `crates/mochi-plugin-sdk/src/feed.rs`

**Interfaces:**
- Produces:
  - `mochi_domain::MarketSummary { symbol, last, bid, ask, open_24h, high_24h, low_24h, turnover_24h: String, listed_at: Option<i64> }`, derives as `Quote`, camelCase on the wire (`open24h`, `turnover24h`, `listedAt`); `listed_at` in ms, left out when `None`.
  - `Request::MarketSummary` (`{"id":2,"method":"market_summary"}`).
  - `FeedInfo::market_summary: bool`, same serde attributes as `instruments_partial`.
  - In `mochi_plugin_sdk::feed`: `pub const MARKET_SUMMARY_CACHE: Duration` (60 s); `pub struct SummaryFields { last, bid, ask, open, high, low, turnover: Option<String>, listed_at: Option<i64> }` (derives `Default`); `pub fn summary_row(symbol: String, fields: SummaryFields) -> Option<MarketSummary>`.
  - `FeedProtocol::market_summary(&self, rest: &Rest) -> impl Future<Output = Result<Vec<MarketSummary>, String>> + Send`, by default `Err("{PROVIDER} has no market summary")`.
  - `PublicFeed::market_summary(&self) -> Result<Vec<MarketSummary>, String>`.

- [ ] **Step 1: Write the failing wire tests** in `wire.rs`

```rust
#[test]
fn market_summary_request_shape() {
    let envelope = Envelope { id: 2, request: Request::MarketSummary };
    let json = serde_json::to_string(&envelope).unwrap();
    assert_eq!(json, r#"{"id":2,"method":"market_summary"}"#);
    assert_eq!(serde_json::from_str::<Envelope>(&json).unwrap(), envelope);
}

/// A plugin from before the field says nothing, and is never asked.
#[test]
fn market_summary_is_off_unless_declared() {
    let mut manifest: Manifest = serde_json::from_str(OKX_0_1_1_MANIFEST).unwrap();
    assert!(!manifest.feed.as_ref().unwrap().market_summary);
    assert!(!serde_json::to_string(&manifest).unwrap().contains("market_summary"));
    manifest.feed.as_mut().unwrap().market_summary = true;
    let json = serde_json::to_string(&manifest).unwrap();
    assert_eq!(serde_json::from_str::<Manifest>(&json).unwrap(), manifest);
}
```

- [ ] **Step 2: Write the failing SDK tests** in `feed.rs`

`summary_row_needs_every_price`: a full row (`last` 2, `bid` 1.9, `ask` 2.1, `open` 1, `high` 3, `low` 1, `turnover` 500) is kept with its strings unchanged and `listed_at: None`. Each of these alone gives `None`: any field absent, empty, `"0"` or `"abc"` (turnover `"0"` is allowed), a negative turnover, `ask` below `bid` (OKX documents this before a pair opens), `high` below `low`.

`market_summary_is_read_once_a_minute` (paused clock), with a protocol that counts its reads: two calls joined with `tokio::join!` make 1 read; a call at 59 s still 1; at 60 s, 2.

`a_failed_market_summary_is_not_kept`: the first read fails and the call returns its text; the next call at the same instant reads again and succeeds.

- [ ] **Step 3: Run them to see them fail**

Run: `cargo test -p mochi-plugin-protocol -p mochi-plugin-sdk -- market_summary summary_row`
Expected: does not compile, `MarketSummary` not found

- [ ] **Step 4: Implement the interfaces above**

The cache is a `tokio::sync::Mutex<Option<(Instant, Result<Vec<MarketSummary>, String>)>>` in `Shared`, held across the read, so a second caller waits for the first and gets its rows, or its error. A later caller never gets an old error: it reads again. It is not in `State`, whose lock is never held across an await. In `serve.rs` the request runs as a feed task like `ListInstruments`, so a slow read does not hold up other requests.

- [ ] **Step 5: Write the schema and the guide**

Run: `MOCHI_UPDATE_SCHEMA=1 cargo test -p mochi-plugin-protocol schema_file_is_current`
In `PLUGIN_PROTOCOL.md`: a row in the methods table, the row's fields with their units and which rows to leave out, and `feed.market_summary` among the optional manifest fields.

- [ ] **Step 6: Run the crates' tests**

Run: `cargo test -p mochi-domain -p mochi-plugin-protocol -p mochi-plugin-sdk`
Expected: PASS

- [ ] **Step 7: Commit** as `Let a plugin answer for its whole market in one request`. The design and this plan, not committed yet, go in a commit of their own before it.

### Task 2: OKX

**Files:**
- Modify: `crates/mochi-okx/src/public.rs`, `crates/mochi-exchange-okx/manifest.json` (`"market_summary": true` in `feed`)
- Test: `crates/mochi-okx/tests/public_feed.rs`, `crates/mochi-exchange-okx/tests/serve.rs`

**Interfaces:**
- Consumes: `FeedProtocol::market_summary`, `summary_row`, `SummaryFields` (Task 1); `parse_okx_instrument`.
- Produces: `OkxFeed`'s `market_summary`, sorted by symbol.

- [ ] **Step 1: Write the failing feed test** `market_summary_joins_tickers_and_contracts`

Extend `okx_rest()` with `/market/tickers` (note that `/market/ticker` is matched by `ends_with`, so the two stay apart) and add `"listTime": "1600000000000"` to the DOGE contract. Tickers: DOGE (`last` 0.1, `bidPx` 0.0999, `askPx` 0.1001, `open24h` 0.09, `high24h` 0.11, `low24h` 0.08, `volCcy24h` 1000000), one with an empty `askPx` whose contract is live, and one with no contract.

```rust
let rows = feed.market_summary().await.unwrap();
assert_eq!(rows.len(), 1);
assert_eq!(rows[0].symbol, "DOGEUSDT");
// Base coins times price: OKX has no USDT turnover for a swap.
assert_eq!(rows[0].turnover_24h, "100000");
assert_eq!(rows[0].listed_at, Some(1_600_000_000_000));
assert_eq!(fake.gets_matching("/market/tickers?instType=SWAP").len(), 1);
```

- [ ] **Step 2: Write the failing serve test** `market_summary_is_declared_and_answered`: `manifest().feed.unwrap().market_summary` is true, and `Request::MarketSummary` answers `Outcome::Ok` with a list that decodes as `Vec<MarketSummary>`, empty with this fake's empty data.

- [ ] **Step 3: Run them to see them fail**

Run: `cargo test -p mochi-okx --test public_feed market_summary` and `cargo test -p mochi-exchange-okx market_summary`
Expected: FAIL, "OKX public has no market summary"

- [ ] **Step 4: Implement**

Read `/api/v5/market/tickers?instType=SWAP` and `/api/v5/public/instruments?instType=SWAP` together. Keep a contract `parse_okx_instrument` accepts; one it answers `Err` for is skipped here, unlike in `instruments`, since this answer decides no spec. `turnover` is `Dec(volCcy24h) × Dec(last)`; `listed_at` is `listTime` when it is a whole number above zero.

- [ ] **Step 5: Run both crates' tests**

Run: `cargo test -p mochi-okx -p mochi-exchange-okx`
Expected: PASS, the golden tests included

- [ ] **Step 6: Commit** as `Answer the whole OKX market in one request`

### Task 3: Bybit

**Files:**
- Modify: `crates/mochi-bybit/src/public.rs`, `crates/mochi-exchange-bybit/manifest.json`
- Test: `crates/mochi-bybit/tests/public_feed.rs`, `crates/mochi-exchange-bybit/tests/serve.rs`

**Interfaces:**
- Consumes: as Task 2, with `parse_instrument`.
- Produces: `BybitFeed`'s `market_summary`, sorted by symbol; private `async fn instrument_rows(rest: &Rest) -> Result<Vec<Value>, String>`, the paged read moved out of `instruments`, which keeps its texts and its `MAX_INSTRUMENT_PAGES` limit.

- [ ] **Step 1: Write the failing feed test** `market_summary_reads_every_page_of_contracts`

The fake answers the first `instruments-info` page with BTCUSDT and a cursor, and the page with `cursor=` with SOLUSDT (`launchTime` "1634000000000") and a `forex` contract. Its routes match by prefix in order, so add the longer path first. Tickers: BTCUSDT with an empty `bid1Price`, SOLUSDT (`turnover24h` "2500000.5"), and the forex pair.

```rust
let rows = feed.market_summary().await.unwrap();
let symbols: Vec<&str> = rows.iter().map(|r| r.symbol.as_str()).collect();
assert_eq!(symbols, ["SOLUSDT"]);
assert_eq!(rows[0].turnover_24h, "2500000.5");
assert_eq!(rows[0].listed_at, Some(1_634_000_000_000));
```

- [ ] **Step 2: Write the failing serve test**, as Task 2 step 2.

- [ ] **Step 3: Run them to see them fail**

Run: `cargo test -p mochi-bybit --test public_feed market_summary` and `cargo test -p mochi-exchange-bybit market_summary`
Expected: FAIL, "Bybit public has no market summary"

- [ ] **Step 4: Implement**

Read `/v5/market/tickers?category=linear` and `instrument_rows` together. Fields: `lastPrice`, `bid1Price`, `ask1Price`, `prevPrice24h` (open), `highPrice24h`, `lowPrice24h`, `turnover24h` (already USDT), `launchTime`.

- [ ] **Step 5: Run both crates' tests**

Run: `cargo test -p mochi-bybit -p mochi-exchange-bybit`
Expected: PASS

- [ ] **Step 6: Commit** as `Answer the whole Bybit market in one request`

### Task 4: Binance

**Files:**
- Modify: `crates/mochi-binance/src/public.rs`, `crates/mochi-exchange-binance/manifest.json`
- Test: `crates/mochi-binance/tests/public_feed.rs`, `crates/mochi-exchange-binance/tests/serve.rs`

**Interfaces:**
- Consumes: as Task 2, with `parse_instrument`.
- Produces: `BinanceFeed`'s `market_summary`, sorted by symbol.

- [ ] **Step 1: Write the failing feed test** `market_summary_joins_prices_book_and_contracts`

Contracts: ETHUSDT (`onboardDate` 1569398400000, a JSON number), a `CURRENT_QUARTER` contract, and ADAUSDT without an `onboardDate`. `24hr` has all three; `bookTicker` has all three.

```rust
let rows = feed.market_summary().await.unwrap();
let listed: Vec<_> = rows.iter().map(|r| (r.symbol.as_str(), r.listed_at)).collect();
assert_eq!(listed, [("ADAUSDT", None), ("ETHUSDT", Some(1_569_398_400_000))]);
```

A second test, `a_pair_without_a_book_is_left_out`: with ETHUSDT missing from `bookTicker`, only ADAUSDT is answered.

- [ ] **Step 2: Write the failing serve test**, as Task 2 step 2. `PublicBinance` answers `[]` to a path it does not know, which suits the two tickers; add `/fapi/v1/exchangeInfo` as `{"symbols":[]}`.

- [ ] **Step 3: Run them to see them fail**

Run: `cargo test -p mochi-binance --test public_feed` and `cargo test -p mochi-exchange-binance market_summary`
Expected: the new tests FAIL, "Binance public has no market summary"

- [ ] **Step 4: Implement**

Read `/fapi/v1/ticker/24hr`, `/fapi/v1/ticker/bookTicker` and `/fapi/v1/exchangeInfo` together. `24hr` has no bid or ask, which is why the book is read too. Fields: `lastPrice`, `openPrice`, `highPrice`, `lowPrice`, `quoteVolume`; `bidPrice`, `askPrice`. `parse_instrument` gets an empty funding map: no spec comes from this answer.

- [ ] **Step 5: Run both crates' tests**

Run: `cargo test -p mochi-binance -p mochi-exchange-binance`
Expected: PASS

- [ ] **Step 6: Commit** as `Answer the whole Binance market in one request`

### Task 5: The core's side

**Files:**
- Modify: `crates/mochi-server/src/runtime/live_feed.rs`, `crates/mochi-server/src/runtime/plugin_feed.rs`
- Test: the test module in `plugin_feed.rs`

**Interfaces:**
- Consumes: `Request::MarketSummary`, `FeedInfo::market_summary`, `MarketSummary` (Task 1).
- Produces, on `LiveFeed`, for phase 2:
  - `fn has_market_summary(&self) -> bool`, default `false`.
  - `fn market_summary(&self) -> FeedResult<'_, Vec<MarketSummary>>`, default `Err("This feed has no market summary")`.

- [ ] **Step 1: Write the failing test** `an_older_plugin_is_never_asked_for_its_market`

```rust
let starts = Arc::new(AtomicUsize::new(0));
let mut manifest = mochi_exchange_bybit::manifest();
assert!(feed(&manifest, starts.clone()).has_market_summary());
manifest.feed.as_mut().unwrap().market_summary = false;
let older = feed(&manifest, starts.clone());
assert!(!older.has_market_summary());
assert_eq!(
    older.market_summary().await.unwrap_err(),
    "Update the Bybit plugin: this version cannot list the whole market"
);
assert_eq!(starts.load(Ordering::SeqCst), 0);
```

- [ ] **Step 2: Write the failing test** `every_feed_says_why_it_has_no_market_summary`: `OfflineFeed` answers `OFFLINE_TEXT`; `NeedsPluginFeed::cannot_start("no".into())` answers `"no"`; a `SwitchFeed` over the Bybit feed answers `has_market_summary()` true, and false once replaced by `OfflineFeed`.

- [ ] **Step 3: Run them to see them fail**

Run: `cargo test -p mochi-server --lib market`
Expected: does not compile, no method `has_market_summary`

- [ ] **Step 4: Implement** the trait methods and their overrides in `OfflineFeed`, `NeedsPluginFeed`, `SwitchFeed` and `PluginFeed`. `SwitchFeed` must forward both, or the OKX feed would always answer the default. The other `LiveFeed` implementations are test fakes and keep the defaults.

- [ ] **Step 5: Run the server's tests**

Run: `cargo test -p mochi-server`
Expected: PASS

- [ ] **Step 6: Commit** as `Let the core ask an exchange plugin for its whole market`

### Task 6: Check it against the real exchanges, then open the PR

**Files:** none, unless a check finds a fault.

- [ ] **Step 1: Ask each real plugin**, for `okx`, `bybit` and `binance`, in Git Bash. It is public data and needs no key. The `sleep` keeps the plugin's input open until it has answered.

```bash
cargo build -p mochi-exchange-okx -p mochi-exchange-bybit -p mochi-exchange-binance
OUT=$(mktemp -d)
for x in okx bybit binance; do
  { printf '%s\n' '{"id":1,"method":"hello","params":{"protocol_version":1}}' '{"id":2,"method":"market_summary"}'; sleep 20; } \
    | "./target/debug/mochi-exchange-$x" | grep '"id":2' > "$OUT/$x.json" &
done
wait; ls -l "$OUT"
```

Expected for each: `outcome.ok` with several hundred rows, BTCUSDT among them with a turnover above 100 million, and a `listedAt` on nearly every row. Count the crypto pairs at 10 million USDT or more, spread at most 0.05%, listed 30 days or more: on 2026-12-24 that was 33 on OKX, 28 on Bybit and 77 on Binance. A count of a different order means a unit is wrong; stop and find out.

- [ ] **Step 2: Run the wider checks**

Run, as CI does: `cargo fmt --check`; `cargo clippy --locked --workspace --all-targets -- -D warnings`; `cargo test --locked --workspace`; and `node --test "scripts/*.test.mjs"`
Expected: all pass

- [ ] **Step 3: Review and publish**

Run CodeRabbit on the branch and assess its findings. Check that `gh api user --jq .login` prints `rinnyanneko`, then push and open a ready-for-review PR to `dev`. Do not merge it.
