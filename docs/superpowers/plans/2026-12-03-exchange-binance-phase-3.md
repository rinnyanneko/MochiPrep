# Binance plugin (phase 3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Owners can connect Binance USDⓈ-M perpetual accounts (Demo Trading and live) and trade them by hand and with agents. The safety rules are the same as on OKX and Bybit. Binance is a third signed plugin, `mochi-exchange-binance`, with its own fake Binance for tests. OKX and Bybit behaviour stays byte-identical.

**Architecture:** Phase 2 built the pattern; this phase follows it.
- **New crate `mochi-binance`**:
  - a signed USDⓈ-M REST client;
  - `BinanceAdapter`, which implements `VenueAdapter`;
  - the public feed, as a `FeedProtocol` for `mochi-plugin-sdk`;
  - a fake Binance behind the `fake` feature.
- **New binary crate `mochi-exchange-binance`**: built on `mochi-plugin-sdk`'s `serve` loop.
- **The adapter translates Binance into the vocabulary in `docs/PLUGIN_PROTOCOL.md`.** The engine changes only where Binance cannot be translated:
  - **No attached legs at all.** Binance takes no stop loss or take profit on the entry order, so the engine places every leg as a standalone algo after the entry fills (ruling 3).
  - **Trailing stops by ratio only.** Binance has no trailing stop by price distance (ruling 4).
  - **Brackets are per account.** Max leverage and maintenance margin come from a signed read, not the public list (ruling 7).
- **The server already has per-exchange feeds, registries, routes and idle stop.** Binance is one more value of `{exchange}`.

**Tech Stack:** Rust 1.99, tokio, reqwest through `mochi_exchange::http`, tokio-tungstenite through the SDK feed driver, hmac/sha2, serde_json, and React.

**Spec:** `docs/superpowers/specs/2026-11-27-modular-exchanges-design.md`:
- sections 1, 2b, 4 and 5;
- phase 3 in section 8;
- the "left to the implementer" list.

The Binance facts below were read on 2026-12-03 from three sources:
- Binance's developer docs and change log (developers.binance.com);
- the generated types and doc comments in Binance's official `binance-connector-js`;
- `clients/derivatives-trading-usds-futures` and `clients/wallet` in that repository.

None of it has been run against Binance.

## Global Constraints

- **Branch and PR.**
  - Branch `claude/exchange-binance-phase-3`, cut from `origin/dev` at 746c55e. One PR to `dev`, which we never merge.
  - Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - Before pushing, `gh api user -q .login` must print `rinnyanneko`.
  - Run CodeRabbit against `dev` before pushing.
- **OKX and Bybit unchanged.**
  - Every OKX and Bybit text, the database contents, `crates/golden` and their wire messages stay byte-identical.
  - Installed OKX 0.1.x and Bybit plugins keep working. To keep that true:
    - protocol changes are additive optional fields with serde defaults;
    - `protocol_version` stays 1;
    - a new field is sent only to a plugin whose manifest declares it.
- **Safety rules stay in the core** (AGENTS.md): withdraw keys refused, typed arming, `pre_trade_refusal` on every order, lookup and never resend, exits while disarmed, and the ledger. The plugin translates and decides nothing.
- **Money.** `Dec` or decimal strings only. The adapter converts a ratio to Binance's percent with `Dec`, never `f64`.
- **Credentials.**
  - Two fields: `api_key` and `secret_key`, HMAC keys only (ruling 12). They reach the plugin over stdin only.
  - Saved keys are sealed in `sealed_exchange_credentials` as `{"apiKey":…,"secretKey":…,"environment":"BINANCE_LIVE"}`.
- **Build environment** (handover):
  - `CARGO_TARGET_DIR=C:\Users\rinny\Documents\GitHub\MochiPrep\target`;
  - `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`;
  - `TMP` and `TEMP` set to `...\target\tmp-frosty`;
  - retry on LNK1104, the c1.dll error, or os error 225.
- **Where Binance code may live.** `mochi-server` gets no normal dependency on `mochi-binance`. Only its dev-dependencies may name `mochi-exchange-binance` (feature `fake`).
- **No placeholders, no claims.** Write no Pionex or sub-account code. Binance is tested only against its fake. `docs/EXCHANGES.md` gets a Binance UNCONFIRMED list.

## Rulings made while planning (the owner may overturn any of them)

1. **Account and margin mode.** Binance is accepted only when all of these hold. Otherwise connect refuses it with a text that says how to change the setting.
   - **One-way mode:** `GET /fapi/v1/positionSide/dual` returns `dualSidePosition` false. If not, the existing one-way text is used.
   - **Single-Asset Mode:** `GET /fapi/v1/multiAssetsMargin` returns `multiAssetsMargin` false. Multi-Assets Mode forces cross margin. New issue: `multi_assets`.
   - **Not Portfolio Margin** (live only): `GET /sapi/v1/account/info` returns `isPortfolioMarginRetailEnabled` not true. New issue: `portfolio_margin`. Demo has no `/sapi`, and Portfolio Margin does not exist there.
   - **Isolated margin per pair.** Binance sets margin type per pair, not per order. The adapter's `set_leverage(symbol, n)` therefore first sends `POST /fapi/v1/marginType` with `ISOLATED`:
     - `-4046` ("No need to change margin type") counts as success;
     - `-4047` and `-4048` (open orders or a position in cross) are a `Rejection`, so the entry is refused before it is sent.

     Positions report `margin_mode` from `GET /fapi/v1/symbolConfig` `marginType`: `ISOLATED` → `isolated`, `CROSSED` → `cross`.
2. **Key permissions** come from `GET /sapi/v1/account/apiRestrictions` on the spot host:
   - `enableWithdrawals` true → refused with the existing text.
   - `enableFutures` false → no trade permission.
   - `enableInternalTransfer` or `permitsUniversalTransfer` true → `can_transfer`, which connects with the phase 2 warning.
   - **On Demo:** see Owner question A.
3. **Protection is placed after the fill** (see Owner question B).
   - New capability `attached_protection: bool`. It defaults to true; Binance declares false.
   - When false:
     - the engine sends the entry with no `attached_algos`;
     - it records each requested leg (SL, TP, trailing) as a deferred protection row, reusing the existing deferred-TP machinery with a new `DEFERRED_SL` marker;
     - it places each leg as a standalone reduce-only algo sized to the filled contracts.
   - **Market entry:** when `place_order` returns and `get_order` shows a fill, the stop loss is sent in the same `submit` call. It does not wait for the next sync.
   - **Limit entry:** each sync that sees new fills places a per-fill stop for the newly filled contracts. The existing per-fill and cover logic merges them.
   - The stop is always sent before the take profit and trailing stop.
4. **Binance algos** go through `POST /fapi/v1/algoOrder` with `algoType=CONDITIONAL`. The old order types on `/fapi/v1/order` fail with `-4120` since 2025-12-09.
   - **Stop loss:** `STOP_MARKET`.
   - **Take profit:** `TAKE_PROFIT_MARKET`.
   - **Trailing:** `TRAILING_STOP_MARKET`.
   - **Every algo is:**
     - `reduceOnly=true`, with an explicit `quantity` (never `closePosition`);
     - `workingType=CONTRACT_PRICE` (last price, like OKX);
     - `priceProtect` left false;
     - named by our `clientAlgoId`.
   - **Trailing stops:**
     - `callbackRate` = our ratio × 100, as a `Dec`. `activatePrice` is our activation price.
     - A spread trailing stop cannot be expressed. A new additive `NativeProtection.trailing_spread: bool` (default true; Binance false) makes `pre_trade_refusal` refuse it with `UNSUPPORTED_PROTECTION: Binance does not hold trailing stops by price distance`.
     - Binance documents a maximum of 20 (since 2026-10-23) but no minimum. A rate outside (0, 20] is refused by the adapter as `Invalid` before sending. The minimum goes on the UNCONFIRMED list.
   - **Lookups and cancels:**
     - `GET /fapi/v1/algoOrder?clientAlgoId=` looks one up;
     - `GET /fapi/v1/openAlgoOrders` lists pending ones;
     - `DELETE /fapi/v1/algoOrder` with `algoId` cancels.
     - The limit is 200 algos across all symbols.
5. **States.**
   - **Orders:** `NEW` → `live`; `PARTIALLY_FILLED` → `partially_filled`; `FILLED` → `filled`; `CANCELED`, `EXPIRED`, `EXPIRED_IN_MATCH` and `REJECTED` → `canceled`, with `executedQty` kept.
   - **Algos:** `NEW` → `live`; `TRIGGERING`, `TRIGGERED` and `FINISHED` → `effective`; `CANCELED`, `EXPIRED` and `REJECTED` → `canceled`.
   - `position_side` is always `net`.
6. **Fills and ids.** `GET /fapi/v1/userTrades` needs `symbol` and a window of at most 7 days, and keeps 3 months.
   - **`trade_id`:**
     - normally the trade `id`;
     - `-id` when the trade's order has a `clientOrderId` starting `autoclose-` (liquidation) or `adl_autoclose` (ADL). The adapter reads that once per unknown `orderId` and caches it.
   - **`bill_id`** = `time * 1000 + id % 1000`, as in Bybit's ruling.
   - **`execution_history(after)`** reads every symbol in the session's symbol set: the registry pairs, plus any symbol with a position or a waiting order or algo. It merges the rows and keeps those below `after`, descending.
   - **`sub_type`.** Binance has no `closedSize`.
     - The fill of a `reduceOnly` order is closing (`5` sell, `6` buy).
     - The fill of our own non-reduce-only order is opening (`3` buy, `4` sell) only when `realizedPnl` is exactly zero.
     - Anything else has no `sub_type`, which reads as no evidence.
   - **`positions_history`** returns no rows. Binance has no closed-position record, so the Arena's Binance view shows open positions only, as Bybit's does.
7. **Contract specs.**
   - **From the public `GET /fapi/v1/exchangeInfo`**, for `contractType=PERPETUAL`, `status=TRADING` and `quoteAsset=USDT`:
     - `PRICE_FILTER.tickSize`;
     - `LOT_SIZE.stepSize` and `minQty`;
     - `venue_contract_value = "1"`, `venue_lot_size = stepSize`.
   - **From the signed `GET /fapi/v1/leverageBracket`:** max leverage and maintenance margin rate. They are per account (`notionalCoef`), and there is no public REST source. So:
     - `VenueContract` gains optional `max_leverage: Option<u32>` and `maintenance_margin_rate: Option<String>`, both additive. They come from the first bracket's `initialLeverage` and `maintMarginRatio`.
     - The manifest's `feed` gains `instruments_partial: bool` (default false; Binance true). The public list then carries `max_leverage: 0` and an empty `maintenance_margin_rate`, which the server never treats as tradable.
     - Connect's existing `contract()` loop fills them in. With two Binance accounts, the registry keeps the lower leverage and the higher rate.
     - A Binance pair whose bracket is not known yet reads as "not known yet", the state the web already shows.
   - **Funding interval:** `GET /fapi/v1/fundingInfo` for listed symbols, and 8 h for the rest, as Binance documents.
8. **Lookups.**
   - `GET /fapi/v1/order` by `origClientOrderId`. `-2013` is `NotFound`.
   - Binance does not find a cancelled or expired order with no fill after 3 days, nor any order after 90 days. A late lookup of a never-filled order therefore reads "does not exist", which is safe.
   - `client_order_lookup_window_secs: null`.
9. **Unknown outcomes**, never `Rejection`:
   - a transport error or timeout after the write;
   - any HTTP 5xx or 408;
   - `-1007`, `-1006`, `-1000` and `-1001`;
   - an unreadable body.

   `429`/`418` and `-1008` on a write are also `Unknown`, which errs to lookup. Every other negative `code` is a `Rejection`, displayed as `Binance <code>: <msg>`. Then:
   - `-2013`, and `-2011` on a cancel → `NotFound`;
   - `-2021` and `-4142` → `TriggerWouldFireNow`;
   - `-4046` and `-4059` (no change needed) → success.
10. **Hosts.**
    - **REST:** live `https://fapi.binance.com`, Demo `https://demo-fapi.binance.com`.
    - **Spot host** for uid and permissions: live `https://api.binance.com`, Demo `https://demo-api.binance.com`.
    - **Public data for both environments:** `wss://fstream.binance.com/public/stream` (`<s>@bookTicker`), `wss://fstream.binance.com/market/stream` (`<s>@markPrice@1s` and `<s>@ticker`), and `https://fapi.binance.com` REST. The old `/ws` and `/stream` paths were retired on 2026-04-23. Whether Demo prices match mainnet is UNCONFIRMED.
    - **Signing:**
      - HMAC-SHA256 over `query + body`, with `timestamp`, `recvWindow=5000` and the `X-MBX-APIKEY` header;
      - the key and signature are marked sensitive in the shared transport;
      - clock offset from `GET /fapi/v1/time` when a session opens.
11. **Account uid.** Binance futures has no uid field.
    - `uid` comes from `GET /api/v3/account` `uid` on the spot host.
    - If that read fails, connect refuses the key: an empty uid would merge accounts.
    - `master_uid` is always absent. Binance gives a sub-account no way to read its master, so phase 4 adds manual grouping.
12. **HMAC keys only.** Binance calls HMAC keys deprecated but still documents them; Ed25519 waits for a later phase. The connect dialog says "Create an HMAC API key".
13. **Plugin lifetime, routes and web** follow phase 2:
    - on-demand start and a 60 s idle stop;
    - `/api/exchange/binance/...`;
    - `AccountVenue` `BINANCE_DEMO` and `BINANCE_LIVE`;
    - badges `Binance Demo` and `Binance`;
    - a Binance Arena view with the open-positions-only note;
    - the trailing control offers ratio only on Binance.

## Owner decisions (2026-12-03)

The owner chose the recommended answer to both questions: Demo keys without a permission endpoint connect with the warning (A), and the stop-after-fill gap is accepted and disclosed, with limit entries allowed (B).

- **A. Demo key permissions.**
  - Binance documents `/sapi` (permissions, Portfolio Margin) only on `api.binance.com`. Demo keys may have no permission endpoint at all.
  - **Recommended:** on Demo, try `demo-api.binance.com/sapi/v1/account/apiRestrictions`.
    - If Binance answers, apply ruling 2.
    - If it answers 404, connect the Demo key with the warning "Binance Demo cannot report this key's permissions. Demo funds are not real." A Demo key moves no real money. Live always requires the read.
  - **Alternative:** refuse Demo keys whose permissions cannot be read. Binance Demo may then be unusable.
- **B. The stop-loss gap.**
  - OKX and Bybit hold the stop from the first fill. Binance cannot: for a short time after each fill, the position has no exchange-held stop.
    - A market entry: the gap lasts one round trip.
    - A limit entry: it lasts until the next sync.
  - **Recommended:** accept it, and say so in the connect dialog, the agent prompt and `docs/EXCHANGES.md`.
  - **Alternative:** limit orders are refused on Binance accounts, so the gap is always one round trip.

## Review Focus

1. **A lost write.**
   - `place_order` and `place_algo` come back `Unknown` after:
     - a timeout once written;
     - a 5xx or 408;
     - `-1007` or `-1006`.
   - The engine resolves it by lookup and never resends.
   - Pinned in Task 2 (`lost_answer_is_unknown`) and Task 6 (`binance_unknown_order_resolved_by_lookup`).
2. **The withdraw key.** `enableWithdrawals: true` is refused even when everything else passes; `enableFutures: false` is refused. Pinned in Task 3 (`api_restrictions_permissions`) and Task 6 (`binance_withdraw_key_refused`).
3. **Stop after fill.**
   - A filled market entry with a stop gets its `STOP_MARKET` before `submit` returns, sized to the fill.
   - A partially filled limit entry gets a stop for the filled part on the next sync.
   - A stop refused with `-2021` closes the position reduce-only after a fresh quote, as OKX's trigger-would-fire path does.
   - Pinned in Task 4 (`unattached_market_entry_stop_in_same_call`, `unattached_partial_fill_gets_per_fill_stop`) and Task 6 (`binance_stop_would_fire_closes`).
4. **Isolated per pair.** An entry on a pair held in cross is refused by `set_leverage`'s `-4048` before the order is sent. Pinned in Task 3 (`cross_pair_refuses_leverage`) and Task 6 (`binance_cross_position_blocks_entry`).
5. **Partial specs never trade.** A Binance pair with no bracket read is not tradable, and an agent on it is skipped with the reason recorded. Pinned in Task 7 (`binance_partial_spec_not_tradable`).

---

### Task 1: Protocol additions

**Files:**
- Modify: `crates/mochi-plugin-protocol/src/{venue.rs,manifest.rs}` and `tests/wire.rs`.
- Regenerate: `docs/plugin-protocol.schema.json`.
- Modify: `docs/PLUGIN_PROTOCOL.md`.

**Interfaces.** All are additive and skipped when at their default:
- `Capabilities.attached_protection: bool`, default `true`;
- `NativeProtection.trailing_spread: bool`, default `true`;
- `AccountModeIssue::{MultiAssets, PortfolioMargin}`;
- `VenueContract.max_leverage: Option<u32>` and `maintenance_margin_rate: Option<String>`;
- `FeedInfo.instruments_partial: bool`, default `false`.

- [ ] **Write the tests:**
  - `okx_0_1_1_manifest_decodes` and `bybit_manifest_decodes`, with the new defaults;
  - `okx_hello_unchanged` and `bybit_hello_unchanged`: byte-identical output;
  - round trips of every new field.
- [ ] **Implement, regenerate the schema, and document each field in `PLUGIN_PROTOCOL.md`. Run `cargo test --workspace`.**
- [ ] **Commit:** `Add unattached-protection, trailing-spread, bracket and account-mode fields to the plugin protocol`.

### Task 2: `mochi-binance` client and fake Binance

**Files:** create `crates/mochi-binance/{Cargo.toml,src/lib.rs,src/client.rs,src/fake.rs}` and `tests/client.rs`.

**Interfaces:**
- `BinanceClient::new(env: BinanceEnv { Demo, Live }, creds, transport: Option<Arc<dyn Transport>>)`, using `mochi_exchange::http`.
- **Signing per ruling 10.** The signed query and body are sent byte for byte.
- **One method per endpoint:**
  - `api_restrictions`, `spot_account_uid`, `account_info_pm`;
  - `position_mode`, `multi_assets`, `symbol_config`;
  - `exchange_info`, `leverage_bracket`, `funding_info`;
  - `set_margin_type`, `set_leverage`;
  - `new_order`, `query_order`, `cancel_order`, `open_orders`;
  - `new_algo`, `query_algo`, `open_algos`, `cancel_algo`;
  - `user_trades(symbol, window | from_id)`, `position_risk`, `balance`, `server_time`.
- **`BinanceError`**, classified per ruling 9. Its display is `Binance <code>: <msg>`.
- **The fake**, behind `fake`, holds:
  - an in-memory one-way account with per-pair margin type, orders and algos (states per ruling 5);
  - trades with ids, liquidation orders named `autoclose-…`, brackets, and the 3-day and 90-day lookup rules.

  It also has switches for:
  - a lost answer after the write, 5xx, 408, `-1007` and `-1008`;
  - a withdraw key, a transfer key, no futures permission;
  - hedge mode, Multi-Assets Mode and Portfolio Margin;
  - a cross pair with a position;
  - `-2021`, and a Demo host with no `/sapi`.

- [ ] **Write the tests:**
  - `signature_matches_binance_example`: derive the expected hex once with Node `crypto` and record it in a comment;
  - `lost_answer_is_unknown`, with one case per cause;
  - `rejection_display`, `not_found_kinds`, `no_change_codes_are_ok` and `trigger_would_fire_kinds`.
- [ ] **Implement, then run** `cargo test -p mochi-binance --features fake`.
- [ ] **Commit:** `Add the Binance USDⓈ-M client and a fake Binance`.

### Task 3: `BinanceAdapter`

**Files:** create `crates/mochi-binance/src/adapter.rs` and `tests/adapter.rs`.

**Interfaces.** `BinanceAdapter` implements `VenueAdapter` per rulings 1–11.
- `capabilities()` returns:
  - `attached_protection: false`;
  - `native_protection { stop_loss: true, take_profit: true, trailing: true, trailing_spread: false }`;
  - `attached_algo_ids: true`.
- `contract()` fills the bracket fields.
- `set_leverage` sets margin type, then leverage.

- [ ] **Write the tests** against the fake:
  - mappings: `order_states_map`, `algo_states_map`, `fill_sub_types`, `trade_and_bill_ids`, `liquidation_trade_ids_negative`;
  - history: `execution_history_spans_symbols_and_descends`, `positions_history_is_empty`;
  - lookups: `get_order_not_found_is_none`, `algo_round_trip_by_client_id`;
  - trailing: `trailing_ratio_to_percent`, `trailing_rate_out_of_range_invalid`;
  - account checks: `api_restrictions_permissions`, `hedge_detected`, `multi_assets_issue`, `portfolio_margin_issue`, `uid_from_spot_account`;
  - margin: `cross_pair_refuses_leverage`;
  - specs: `contract_carries_bracket`.
- [ ] **Implement, then run the tests.**
- [ ] **Commit:** `Add the Binance venue adapter`.

### Task 4: The engine places unattached protection after the fill

**Files:**
- Modify: `crates/mochi-exchange/src/engine/{mod.rs,protection.rs,refusal.rs}` and `crates/mochi-exchange/src/venue.rs`.
- Modify: `crates/mochi-plugin-host/src/venue.rs`.
- Tests: `crates/mochi-okx/tests/`, plus a test adapter with `attached_protection: false`.

**Interfaces.**
- `pre_trade_refusal` refuses a spread trailing stop when `!trailing_spread`, at entry and at placement, as phase 2 did for `trailing`.
- When `!attached_protection`:
  - `to_body` attaches nothing;
  - `record_deferred_protection` also records the SL as `DEFERRED_SL` (and TP and trailing whether or not both are set);
  - `submit` places a deferred SL as soon as a market entry's outcome shows a fill;
  - sync places per-fill stops for new fills of an open limit entry.

  When it is true, every OKX and Bybit path is unchanged.

- [ ] **Write the tests:**
  - `unattached_market_entry_stop_in_same_call`;
  - `unattached_partial_fill_gets_per_fill_stop`;
  - `unattached_stop_before_tp`;
  - `unattached_unknown_stop_resolved_by_lookup`;
  - `spread_trailing_refused_without_support`, by hand and by an agent;
  - the whole existing OKX engine suite and the Bybit tests must pass untouched.
- [ ] **Implement, then run** `cargo test --workspace`.
- [ ] **Commit:** `Place protection after the fill on exchanges without attached legs`.

### Task 5: Public feed and the plugin binary

**Files:**
- Create: `crates/mochi-binance/src/public.rs` and `tests/public_feed.rs`.
- Create: `crates/mochi-exchange-binance/{Cargo.toml,src/lib.rs,src/main.rs,manifest.json}` and `tests/serve.rs`.

**Interfaces.**
- **`BinanceFeed: FeedProtocol`** over two SDK connections: `/public/stream` and `/market/stream`.
  - **`Quote`:**
    - `bid` and `ask` from `bookTicker` (`b`, `a`);
    - `last` from `ticker` `c`;
    - `mark`, `funding_rate` and `next_funding_time` from `markPrice` (`p`, `r`, `T`);
    - `ts` from the older of the mark and ticker streams' event times `E`, so a stalled stream shows as stale.
  - **Payloads:** unknown fields such as `st` and `ps` are ignored.
  - **`candles`:** `GET /fapi/v1/klines`, already oldest first.
  - **`list_instruments`:** per ruling 7.
  - **`history_bars`:** not served.
- **The manifest:**
  - `id: "binance"`, `name: "Binance"`;
  - credential fields `api_key` (label "API Key") and `secret_key` (label "Secret Key");
  - `environments ["demo","live"]`;
  - the capabilities from Task 3, plus `key_permissions: true` and `demo: true`;
  - `domains ["fapi.binance.com","demo-fapi.binance.com","api.binance.com","demo-api.binance.com","fstream.binance.com"]`;
  - `instrument_ids { quote_suffix: "USDT", template: "{base}USDT", keep_if_contains: "" }`;
  - `pages { recent_fills: 100, execution_history: 100, positions_history: 100 }`;
  - `feed.instruments_partial: true`.

- [ ] **Write the tests:**
  - `quote_merges_three_streams`, `stale_stream_keeps_last_values` (the quote's time stays the older stream's), `klines_oldest_first`;
  - `serve_answers_hello_with_manifest`, `serve_returns_on_stdin_eof`, `history_bars_is_invalid`.
- [ ] **Implement, then run the tests.**
- [ ] **Commit:** `Add the Binance public feed and the mochi-exchange-binance plugin`.

### Task 6: Server: connect and trade Binance

**Files:**
- Modify: `crates/mochi-server/src/runtime/{exchange.rs,plugins.rs,vault.rs}` and `routes/exchange.rs`, only where they name exchanges or issues.
- Test: `crates/mochi-server/tests/binance.rs`.

**Interfaces.**
- `key_refusal` maps the new issues to these core texts:
  - `MultiAssets`: `Turn off Multi-Assets Mode on this Binance futures account first. MochiPrep trades Binance perpetuals only in Single-Asset Mode with isolated margin.`
  - `PortfolioMargin`: `This Binance account uses Portfolio Margin. MochiPrep trades Binance perpetuals only in a classic USDⓈ-M futures account.`
- Connect fills a partial registry from `contract()` per ruling 7.
- Unlock reconnects saved Binance keys through every check, never armed.

- [ ] **Write the tests:**
  - connect checks: `binance_connect_demo`, `binance_withdraw_key_refused`, `binance_transfer_key_warns`, `binance_hedge_refused`, `binance_multi_assets_refused`, `binance_portfolio_margin_refused`, `binance_uid_unreadable_refused`;
  - trading: `binance_unknown_order_resolved_by_lookup`, `binance_stop_would_fire_closes`, `binance_cross_position_blocks_entry`;
  - unlock: `binance_saved_key_reconnects_disarmed`;
  - unchanged paths: `okx_and_bybit_routes_unchanged`, by running the existing suites.
  - Owner decision A: `binance_demo_without_sapi_connects_with_warning`, and `binance_live_without_sapi_refused`.
- [ ] **Implement, then run** `cargo test --workspace`.
- [ ] **Commit:** `Connect and trade Binance accounts through the Binance plugin`.

### Task 7: Quotes, candles and partial specs per exchange

**Files:** `crates/mochi-server/src/runtime/{live_feed.rs,plugin_feed.rs,agent_cycle.rs,mod.rs}` and `routes/{market.rs,instruments.rs}`.

**Interfaces.**
- An exchange whose feed declares `instruments_partial` keeps its listed pairs as "known, not tradable" until a bracket read completes them.
- `pre_trade_refusal`, sizing and agents treat such a pair as not listed yet.

- [ ] **Write the tests:**
  - `binance_refusal_uses_binance_quotes`, `binance_agent_reads_binance_candles`;
  - `binance_partial_spec_not_tradable`, `two_accounts_keep_safer_bracket`;
  - `binance_plugin_stops_when_idle`.
- [ ] **Implement, then run** `cargo test --workspace`.
- [ ] **Commit:** `Serve Binance quotes, candles and account-completed specs`.

### Task 8: Web

**Files:**
- `packages/shared/src/domain.ts`;
- `apps/web/src/{lib/venue.ts,components/ExchangeCard.tsx,components/trading.tsx,pages/Arena.tsx}`;
- the agent dialog, and the tests for each.

**Interfaces.**
- `BINANCE_DEMO` and `BINANCE_LIVE`, with badges `Binance Demo` and `Binance`.
- The connect dialog is built from the manifest. The Binance note reads:
  > Use one-way mode, Single-Asset Mode and isolated margin. Create an HMAC API key with Futures enabled and Withdrawals off. Binance cannot hold a stop on an order before it fills, so each new position is briefly unprotected until MochiPrep places its stop.
- The trailing control offers ratio only on Binance.
- The Arena shows a Binance view with the open-positions note.

- [ ] **Write the vitest cases:**
  - the dialog renders the two Binance fields and the note;
  - the OKX and Bybit dialogs are unchanged;
  - the spread option is hidden for Binance;
  - the Arena note shows.
- [ ] **Run** `pnpm typecheck`, `pnpm test` and `pnpm build`.
- [ ] **Commit:** `Connect Binance from Settings`.

### Task 9: Catalog, release, dev, memory and docs

- [ ] **Release builds.** Each leg builds, packages and signs `binance-<triple>.mochiplugin`, and `plugins.json` lists it. `pnpm dev` installs all three plugins. `measure:memory` reports the Binance plugin when it runs; the gates are unchanged.
- [ ] **Run** `node --test "scripts/*.test.mjs"`.
- [ ] **`docs/EXCHANGES.md`: a Binance appendix.**
  - **Setup.**
  - **What differs:**
    - the stop after the fill;
    - ratio-only trailing stops;
    - per-pair isolated margin;
    - no closed-position history;
    - HMAC keys only.
  - **The UNCONFIRMED list:**
    - every ruling marked so;
    - the Demo `/sapi` behaviour and Demo uid;
    - Demo prices;
    - the minimum `callbackRate`;
    - liquidation and ADL id prefixes;
    - the `sub_type` inference;
    - error codes the fake invents;
    - and "never run against Binance Demo or a real account".
- [ ] **`docs/API_KEYS.md`:** a Binance section.
- [ ] **AGENTS.md and README:** add the two Binance crates and Binance to the exchange lists.
- [ ] **Commit:** `Build, sign, list and document the Binance plugin`.

### Task 10: Verify, review, PR

- [ ] **Run every check:**
  - `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`;
  - `pnpm build`, `pnpm typecheck` and `pnpm test`;
  - `node --test "scripts/*.test.mjs"`;
  - `pnpm test:e2e`;
  - `pnpm measure:memory`.
- [ ] **Review:** a whole-branch review, then CodeRabbit against `dev`; fix the findings.
- [ ] **Publish:** check the login, push, and open a ready-for-review PR to `dev`. Its body lists the rulings, the owner's answers, the UNCONFIRMED list and what was not verified.
