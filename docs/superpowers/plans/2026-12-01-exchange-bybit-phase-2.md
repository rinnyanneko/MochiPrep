# Bybit plugin (phase 2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Owners can connect Bybit USDT perpetual accounts (Demo Trading and live) and trade them by hand and with agents. MochiPrep keeps the same safety rules as on OKX. Bybit is a second signed plugin, `mochi-exchange-bybit`, with its own fake Bybit for tests. Each Bybit account trades on Bybit's own prices and contract specs. OKX behaviour stays byte-identical.

**Architecture:**
- **New crate `mochi-bybit`**, the Bybit counterpart of `mochi-okx`:
  - a signed V5 REST client;
  - `BybitAdapter`, which implements `VenueAdapter`;
  - the Bybit public feed (WebSocket tickers, klines, instruments);
  - a fake Bybit behind the `fake` feature.
- **New binary crate `mochi-exchange-bybit`**: it serves the plugin protocol on top of `mochi-bybit`, like `mochi-exchange-okx`.
- **The engine keeps speaking the protocol vocabulary it already reads**: OKX's states, sub types, `net`, `isolated`, numeric trade and bill ids. The Bybit adapter translates Bybit into that vocabulary. The vocabulary is written down in `docs/PLUGIN_PROTOCOL.md` for every plugin author. The engine changes only where Bybit cannot be translated faithfully:
  - unsupported protection kinds;
  - attached stop-loss/take-profit legs that cannot carry our id.
- **The server grows from one live feed to one feed per exchange.** A Bybit account's engine, risk checks and agents read Bybit quotes and candles. Paper trading and replay stay on OKX.

**Tech Stack:** Rust 1.99, tokio, reqwest (as `mochi-okx` uses it), tokio-tungstenite (as the OKX public feed uses it), hmac/sha2, serde_json. React for the web UI.

**Spec:** `docs/superpowers/specs/2026-11-27-modular-exchanges-design.md`: sections 1, 2b, 4 and 5, phase 2 in section 8, and the "left to the implementer" list. The Bybit facts below come from Bybit's V5 docs, read on 2026-12-01 and never run against Bybit.

## Global Constraints

- **Branch and PR.**
  - Branch `claude/exchange-bybit-phase-2`, cut from `origin/dev` at 5aefa0e. One PR to `dev`, which we never merge.
  - Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - Before pushing, `gh api user -q .login` must print `rinnyanneko`.
  - Run CodeRabbit against `dev` before pushing.
- **OKX unchanged.**
  - Every OKX text, the database contents, `crates/golden` and the OKX wire messages stay byte-identical.
  - An installed OKX plugin 0.1.1 from phase 1b must keep working with the new server, since installed plugins are not updated automatically. Two rules make that hold:
    - Protocol changes are additive optional fields with serde defaults. `protocol_version` stays 1.
    - The core sends a new field only to a plugin whose manifest declares the matching capability.
- **Safety rules stay in the core** (AGENTS.md):
  - a withdraw-capable key is always refused;
  - arming always takes the typed phrase;
  - every order passes `pre_trade_refusal`;
  - an unknown outcome is resolved by lookup and never resent;
  - exits stay possible when disarmed;
  - every wallet or margin change goes through the ledger.
  The Bybit plugin translates. It decides nothing.
- **Money.** Every amount is `Dec` or a decimal string, never `f64`. Bybit returns numbers as strings, and they pass through as `VenueField` text unchanged.
- **Credentials.**
  - Bybit takes two fields, `api_key` and `secret_key`. Like OKX's, they reach the plugin only over stdin.
  - They are saved sealed in the existing generic `sealed_exchange_credentials` rows. The saved JSON is `{"apiKey":…,"secretKey":…,"environment":"BYBIT_LIVE"}`, built by the existing `SavedKey`.
- **Tests and build environment.** `cargo test --workspace` passes after every task. Use the handover build environment:
  - `CARGO_TARGET_DIR=C:\Users\rinny\Documents\GitHub\MochiPrep\target`
  - `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`
  - `TMP` and `TEMP` set to `...\target\tmp-frosty`
  - Use `-j 1` on LNK1104.
- **Where Bybit code may live.** `mochi-server` gets no normal dependency on `mochi-bybit`. Only its dev-dependencies may name `mochi-exchange-bybit` (feature `fake`).
- **No placeholders.** Write no code for Binance or Pionex. Never claim Bybit works against the real exchange: like OKX, it is tested only against its fake. `docs/EXCHANGES.md` gets a Bybit UNCONFIRMED list.

## Rulings made while planning (the owner may overturn any of them)

1. **Account and margin mode.** Bybit is accepted only when all three hold, and otherwise refused at connect with a text that says how to change the setting:
   - the account is a Unified Trading Account: `/v5/account/info` `unifiedMarginStatus` is 3, 4, 5 or 6;
   - the account-wide margin mode is `ISOLATED_MARGIN`;
   - USDT perpetuals are in one-way mode: `positionIdx` 0 on `/v5/position/list` for each registered pair, which Bybit returns even at size 0.

   **Why:** the risk engine's margin and liquidation maths assume isolated one-way positions, as on OKX. Bybit sets isolated margin per account, not per order, so MochiPrep cannot ask for it on each order the way it does on OKX. Classic accounts are refused.
2. **No trailing stops on Bybit.** Bybit's trailing stop is a position setting (`/v5/position/trading-stop`). It has no order id and no client id, and it takes a price distance only. MochiPrep could not look it up after an unknown outcome. So the Bybit manifest declares `native_protection.trailing = false`, and the core refuses trailing stops on Bybit accounts, whether entered by hand or by an agent. The agent prompt says they are unavailable there. The core does not fall back to a stop managed by MochiPrep itself; spec section 7 allows that for Pionex only.
3. **Attached stop-loss and take-profit.**
   - An entry's SL/TP is sent with the order: `tpslMode=Partial`, `slOrderType=Market` and `tpOrderType=Market`, triggered by `LastPrice` like OKX's default. That keeps the stop in place from the first fill, with no gap.
   - Bybit gives those legs ids of its own, linked to the entry by `parentOrderLinkId`. So:
     - the manifest declares a new capability, `attached_algo_ids: false` (it defaults to `true`, which OKX keeps);
     - the adapter reports each such leg with `parent_client_order_id` and `leg` (`sl` or `tp`);
     - for such a venue, the engine matches attached legs by (parent client id, leg) instead of by the leg's client id.
   - Standalone algos (replacements and later edits) are Bybit conditional orders: `triggerPrice`, `triggerDirection`, `reduceOnly`, `closeOnTrigger`, Market. They carry our `orderLinkId`, so they are looked up by it as today.
   - It is not verified on real Bybit that attached legs behave this way, so it goes on the UNCONFIRMED list.
4. **Transfer permission.**
   - A key with `Wallet: AccountTransfer`, `SubMemberTransfer` or `SubMemberTransferList` may connect. The connect answer and the account row then warn: "This key can transfer funds out of this account."
   - `Wallet: Withdraw` is refused with the existing text.
   - `readOnly = 1`, or no `ContractTrade: Order`, counts as no trade permission.
   - Carried in a new `VenueAccountConfig.can_transfer`, defaulting to `false`. OKX always reports `false`, since OKX's `perm` has no transfer permission.
5. **Account mode texts are the core's.** A new optional `VenueAccountConfig.account_mode_issue` enum (`not_unified`, `not_isolated_margin`) picks a core-owned text. When it is absent, OKX's existing "Spot mode" text is used, unchanged.
6. **Contract size.** Bybit's linear `qty` is in the base coin. A Bybit instrument spec therefore has `venue_contract_value = "1"` and `venue_lot_size = qtyStep`, with tick, minimum size and maximum leverage from `instruments-info`. The field names stay as they are: renaming them would only churn the OKX serialization, and the spec allowed but did not require the rename.
7. **Bybit's registry** is filled from the plugin's `list_instruments` when the Bybit plugin starts: `DEFAULT_SYMBOLS` plus any symbol an agent or position on a Bybit account uses. The connect check compares the account's answers with that registry, as for OKX. A symbol Bybit does not list cannot be chosen for a Bybit agent. An existing agent skips it, with the reason recorded.
8. **Ids the engine reads as numbers.** The engine pages execution history by a numeric bill id and orders fills by a numeric trade id. Bybit has `execId` (a UUID) and `seq` (a sequence per symbol). The adapter reports:
   - `trade_id = seq`;
   - for `BustTrade` and `AdlTrade`, `-seq`, since OKX's liquidation and ADL ids are negative and the engine reads them as system fills;
   - `bill_id = execTime_ms * 1000 + (seq % 1000)`;
   - `execution_history(after)` as `endTime = after / 1000` with the rows at or above `after` filtered out.

   The fake pins all of it, and it goes on the UNCONFIRMED list.
9. **States.**
   - Orders: `New` and `Untriggered` → `live`; `PartiallyFilled` → `partially_filled`; `Filled` → `filled`; `Cancelled`, `Rejected` and `Deactivated` → `canceled`, with `cumExecQty` kept as `filled_size`.
   - Algos: `Untriggered` → `live`; `Triggered`, `New` and `Filled` → `effective`; `Cancelled`, `Deactivated` and `Rejected` → `canceled`.
   - Fill `sub_type` from side and `closedSize`: opening buy → `3`, opening sell → `4`, closing sell → `5`, closing buy → `6`.
   - `position_side` is always `net`, and `margin_mode` is always `isolated` (the connect check guarantees both).
10. **Lookups.**
    - `get_order` first reads `/v5/order/realtime` by `orderLinkId`, which includes the 500 most recent closed orders.
    - Then it reads `/v5/order/history` by `orderLinkId` over the last 7 days.
    - It returns `None` only when both answer with an empty list.
    - Bybit keeps cancelled and rejected orders without fills for only 24 hours. An older lookup therefore reads "does not exist", which is safe: such an order never filled. The manifest declares `client_order_lookup_window_secs: null`, as the engine has no use for a 24-hour window on unfilled orders. It goes on the UNCONFIRMED list.
11. **Unknown outcomes.** These are `Unknown`, never `Rejection`:
    - a transport error or timeout after the request was written;
    - HTTP 5xx;
    - `retCode` 10000 (server timeout) or 10016 (server error);
    - an unreadable body.

    `retCode` 10002 (time window) and 10006 (rate limit) on a write are also `Unknown`, which errs to lookup. Every other non-zero `retCode` is a `Rejection`, displayed as `Bybit <code>: <msg>`. Then:
    - `110001` "Order does not exist" → `RejectKind::NotFound`;
    - `110043` "leverage not modified" → success.

    A duplicate `orderLinkId` (110072) is a `Rejection`. The engine never resends, so it can only appear if Bybit already holds the order; the next sync resolves it by lookup.
12. **Hosts.**
    - REST: live `https://api.bybit.com`, Demo `https://api-demo.bybit.com`.
    - Public data, for both: `wss://stream.bybit.com/v5/public/linear` and `https://api.bybit.com`. Bybit says demo public data is mainnet's.
    - `recv_window` 5000 ms.
    - The plugin reads `/v5/market/time` when a session opens, and corrects its timestamps by the measured offset.
13. **The Bybit plugin runs only while needed.** It starts when a Bybit account connects, reconnects on unlock, or is installed while such an account exists. It stops 60 s after its last session closes and no Bybit quote is in use (spec: idle shutdown, deferred to "the second exchange"). The OKX plugin keeps running online, as today. The memory gate is unchanged: backend ≤ 32 MiB, each plugin ≤ 20 MiB. `measure:memory` reports the Bybit plugin when it can start it against the fake.
14. **Routes.**
    - The generic routes take the exchange as a lowercase path segment: `POST /api/exchange/{exchange}/connect`, `/{exchange}/{id}/disconnect`, `/{exchange}/{id}/arm` and `/{exchange}/{id}/disarm`.
    - A connect posts `{ name, environment, fields: {api_key, …}, limits, remember }`.
    - The existing `/api/exchange/okx/...` routes keep their exact request shapes. `okx` is simply one value of `{exchange}`, and the old OKX body (`apiKey`, `secretKey`, `passphrase`) is still accepted there.
15. **`AccountVenue` in the web types** widens to `'PAPER' | 'OKX_DEMO' | 'OKX_LIVE' | 'BYBIT_DEMO' | 'BYBIT_LIVE'`. Binance and Pionex values wait for their phases.

## Review Focus

1. **A Bybit write with a lost answer.**
   - `place_order` and `place_algo` must come back `Unknown` after:
     - a timeout or transport error once the request is written;
     - an HTTP 5xx;
     - `retCode` 10000 or 10016.
   - The engine must resolve it with `get_order`/`get_algo` and never resend.
   - Pinned in Task 3 (`lost_answer_is_unknown`, one case per cause) and Task 6 (`bybit_unknown_order_resolved_by_lookup`).
2. **The withdraw key.**
   - `Wallet: ["Withdraw"]` must be refused even when every other check passes. `readOnly: 1` must be refused as no trade permission.
   - A transfer-only key connects and shows the warning.
   - Pinned in Task 3 (`query_api_permissions`) and Task 6 (`bybit_withdraw_key_refused`, `bybit_transfer_key_warns`).
3. **Attached legs.**
   - A filled entry with attached SL/TP must show both legs as alive and matched to the entry's rows.
   - Replacing the stop must place the new conditional order, and see it accepted, before it cancels the old leg.
   - Pinned in Task 4 (`attached_legs_match_by_parent`) and Task 6 (`bybit_stop_replaced_before_cancel`).
4. **Trailing stops** are refused on Bybit before anything is sent, and an agent's trailing stop is refused with the same text. Pinned in Task 4 (`trailing_refused_without_native_support`).
5. **Old OKX plugin compatibility.** A 0.1.1 OKX manifest without the new capability fields decodes with defaults, and OKX requests carry no new fields. Pinned in Task 1 (`okx_0_1_1_manifest_decodes`, `okx_requests_unchanged`).
6. **Quotes per exchange.** A Bybit account's `pre_trade_refusal` must use Bybit quotes. With no Bybit quote it refuses `NO_MARKET_DATA`, even while OKX quotes for the same symbol are fresh. Pinned in Task 7 (`bybit_refusal_uses_bybit_quotes`).

---

### Task 1: Protocol additions and the vocabulary doc

**Files:**
- Modify: `crates/mochi-plugin-protocol/src/{venue.rs,manifest.rs,messages.rs}` and `crates/mochi-plugin-protocol/tests/wire.rs`.
- Regenerate: `docs/plugin-protocol.schema.json`, with `MOCHI_UPDATE_SCHEMA=1`.
- Modify: `docs/PLUGIN_PROTOCOL.md`.

**Interfaces (all additive, serde `default`, and skipped when `None` or `false`):**
- `VenueAccountConfig`:
  - `can_transfer: bool`;
  - `account_mode_issue: Option<AccountModeIssue>`, with `AccountModeIssue { NotUnified, NotIsolatedMargin }` in snake_case.
- `Capabilities.attached_algo_ids: bool`, with a serde default of `true`.
- `VenueAlgo`:
  - `parent_client_order_id: Option<VenueField>`;
  - `leg: Option<VenueField>`, which is `sl` or `tp`.
- `VenueCall::GetAlgo` gains `attached: Option<AttachedRef { symbol, parent_client_order_id, leg }>`, sent only when it is `Some`.

Steps:
- [ ] **Write the tests:**
  - `okx_0_1_1_manifest_decodes`: the 1b `manifest.json` text decodes, with `attached_algo_ids == true`.
  - `okx_requests_unchanged`: `GetAlgo` without `attached` serializes exactly as in 1b.
  - Round trips of the new fields.
- [ ] **Implement, regenerate the schema, and run** `cargo test --workspace`.
- [ ] **Add "Values the core reads" to `docs/PLUGIN_PROTOCOL.md`.** List every string and number value the engine compares, taken from `crates/mochi-exchange/src/engine` (grep `strict(` and `Some("`):
  - order states (`live`, `partially_filled`, `filled`, `canceled`, `mmp_canceled`);
  - algo states (`live`, `partially_effective`, `effective`, `canceled`);
  - `order_type` `move_order_stop`;
  - `position_side` `net`;
  - `margin_mode` `isolated`;
  - fill `sub_type` `3` to `6`;
  - positive trade ids for ordinary fills and negative ones for liquidation and ADL;
  - numeric bill ids, descending by page;
  - `after` semantics.

  State that sizes are contracts (`size × contract_value` = base units).
- [ ] **Commit:** `Add transfer, account-mode and attached-leg fields to the plugin protocol`.

### Task 2: `mochi-bybit` client and fake Bybit

**Files:**
- Create: `crates/mochi-bybit/{Cargo.toml,src/lib.rs,src/client.rs,src/fake.rs}` and `crates/mochi-bybit/tests/client.rs`.

**Interfaces:**
- `BybitClient::new(env: BybitEnv { Demo, Live }, creds, transport: Option<Arc<dyn Transport>>)`. `Transport` is shaped like `mochi_okx::Transport`, so the fake plugs in.
- Signing:
  - The headers are `X-BAPI-API-KEY`, `X-BAPI-TIMESTAMP`, `X-BAPI-SIGN` and `X-BAPI-RECV-WINDOW: 5000`.
  - The signature is the lowercase hex HMAC-SHA256 of `timestamp + api_key + recv_window + (query string | JSON body)`.
  - The JSON body is signed and sent as the exact same bytes.
- One method per endpoint the adapter needs:
  - `query_api`, `account_info`, `wallet_balance`;
  - `positions(symbol | settleCoin, cursor)`;
  - `instruments(cursor)`, which pages until `nextPageCursor` is empty;
  - `set_leverage`, `create_order`, `order_realtime`, `order_history`;
  - `cancel_order`, `cancel_batch` (≤ 20 per request);
  - `executions`, `closed_pnl`, `server_time`.
- `BybitError`, classified per ruling 11, becomes `VenueError` in the adapter. Its display is `Bybit <code>: <msg>`.
- The fake, behind `fake`:
  - an in-memory UTA account with one-way, isolated positions, orders, conditional orders and attached partial TP/SL legs linked by `parentOrderLinkId`, and executions with `seq`;
  - switches that inject a lost answer after the write is applied, a 5xx, `retCode` 10000, 10006 and 110001, a withdraw key, a transfer key, a Classic account, cross margin and hedge mode.

Steps:
- [ ] **Write the tests:**
  - `signature_matches_bybit_example`: a fixed timestamp, key, secret and body give a known hex string. Derive it once with an independent HMAC (Node `crypto` in a comment), not from our own code.
  - `lost_answer_is_unknown`: one case per cause.
  - `rejection_display`, `not_found_kind` and `leverage_unchanged_is_ok`.
  - `query_api_permissions`: the field parsing for the withdraw, transfer, read-only and trade cases.
  - `instruments_pages_until_cursor_empty`.
- [ ] **Implement, then run** `cargo test -p mochi-bybit --features fake`.
- [ ] **Commit:** `Add the Bybit V5 client and a fake Bybit`.

### Task 3: `BybitAdapter`

**Files:**
- Create: `crates/mochi-bybit/src/adapter.rs` and `crates/mochi-bybit/tests/adapter.rs`.

**Interfaces:** `BybitAdapter` implements `VenueAdapter`. Every mapping follows rulings 1–11. `account_config`:
- reads `query_api` and `account_info`, plus `position/list` for each symbol it is given;
- returns `uid = userID`;
- returns `master_uid = parentUid` unless that is `"0"`;
- sets `can_withdraw`, `can_trade`, `can_transfer`, `one_way_mode`, `account_mode_ok` and `account_mode_issue`.

`account_config` has no symbol argument. One-way mode is therefore read from the positions of `DEFAULT_SYMBOLS` and of any open position. A hedge-mode account shows `positionIdx` 1 or 2 on every symbol.

Steps:
- [ ] **Write the tests** against the fake, one per row of rulings 8–10:
  - `order_states_map`, `algo_states_map`, `fill_sub_types`, `trade_and_bill_ids`;
  - `execution_history_pages_descend`, `positions_history_after_is_exclusive`;
  - `get_order_reads_realtime_then_history`, `get_order_none_only_when_both_empty`;
  - `attached_legs_reported_with_parent`, `standalone_algo_round_trip`;
  - `balance_reads_unified_usdt`;
  - `query_api_permissions`, `classic_account_refused_issue`, `cross_margin_issue`, `hedge_mode_detected`.
- [ ] **Implement, then run the tests.**
- [ ] **Commit:** `Add the Bybit venue adapter`.

### Task 4: The engine acts on capabilities

**Files:**
- Modify: `crates/mochi-exchange/src/engine/{mod.rs,protection.rs,refusal.rs,sync.rs}` and `crates/mochi-exchange/src/venue.rs`.
- Modify: `crates/mochi-plugin-host/src/venue.rs`, which forwards `capabilities()` and the new `get_algo` hint.
- Test: `crates/mochi-okx/tests/` (engine tests live there) plus a small capability-flagged test adapter in `mochi-exchange`'s tests.

**Interfaces:**
- `VenueAdapter` gains these methods:
  - `fn capabilities(&self) -> Capabilities`, which defaults to everything supported with `attached_algo_ids: true`, so OKX is unchanged;
  - `fn get_attached_algo(&self, client_algo_id, attached: AttachedRef)`, which defaults to `get_algo(client_algo_id)`.
- `pre_trade_refusal` refuses a trailing stop when `!capabilities().native_protection.trailing`, with `UNSUPPORTED_PROTECTION: {venue} does not hold trailing stops`. The same check covers a stop loss and a take profit, though Bybit declares both.
- When `!attached_algo_ids`:
  - in sync and protection, the pending-algo match also keys rows by (`parent client id`, `leg`);
  - `get_algo` for a leg row whose parent was placed with attached legs goes through `get_attached_algo`.

  When `attached_algo_ids` is true, every OKX code path stays the same and calls the same methods.

Steps:
- [ ] **Write the tests:**
  - `trailing_refused_without_native_support`;
  - `attached_legs_match_by_parent`, on a test adapter with `attached_algo_ids: false`;
  - `okx_paths_unchanged`: the existing OKX engine suite must pass untouched.
- [ ] **Implement, then run** `cargo test --workspace`.
- [ ] **Commit:** `Let the engine act on plugin capabilities: refuse unsupported protection, match attached legs by parent`.

### Task 5: Bybit public feed and the plugin binary

**Files:**
- Create: `crates/mochi-bybit/src/public.rs` and `crates/mochi-bybit/tests/public_feed.rs`.
- Create: `crates/mochi-exchange-bybit/{Cargo.toml,src/lib.rs,src/main.rs,manifest.json}` and `crates/mochi-exchange-bybit/tests/serve.rs`.

**Interfaces:**
- `BybitPublicFeed`:
  - subscribes to `tickers.<SYMBOL>` and merges deltas into the last snapshot;
  - pings every 20 s and reconnects with backoff;
  - emits `Quote` from `bid1Price`, `ask1Price`, `lastPrice`, `markPrice`, `fundingRate` and `nextFundingTime`, with the event timestamp;
  - `candles` comes from `/v5/market/kline`, reversed to oldest first;
  - `list_instruments` comes from `instruments-info`, per ruling 6, with status `Trading` only;
  - `history_bars` is not served: the manifest `feed.history_page` is absent and the call answers `Invalid`. Replay stays OKX.
- `serve(input, output, BybitPluginOptions)` mirrors the OKX plugin.
- The manifest:
  - `id: "bybit"`, `name: "Bybit"`;
  - credential fields `api_key` and `secret_key`;
  - `environments ["demo","live"]`;
  - `native_protection { stop_loss: true, take_profit: true, trailing: false }`;
  - `key_permissions: true`, `demo: true`, `attached_algo_ids: false`;
  - `domains ["api.bybit.com","api-demo.bybit.com","stream.bybit.com"]`;
  - `instrument_ids { quote_suffix: "USDT", template: "{base}USDT", keep_if_contains: "" }`;
  - `pages { recent_fills: 100, execution_history: 100, positions_history: 100 }`.

Steps:
- [ ] **Write the tests:**
  - `ticker_delta_merges`, `ping_every_20s`, `kline_oldest_first`;
  - `serve_answers_hello_with_manifest` and `serve_returns_on_stdin_eof`;
  - `history_bars_is_invalid`.
- [ ] **Implement, then run the tests.**
- [ ] **Commit:** `Add the Bybit public feed and the mochi-exchange-bybit plugin`.

### Task 6: Server: connect and trade any installed exchange

**Files:**
- Modify: `crates/mochi-server/src/runtime/{exchange.rs,plugins.rs,exchange_sync.rs,vault.rs,mod.rs}`, `crates/mochi-server/src/routes/exchange.rs` and `crates/mochi-server/src/validate/exchange.rs`.
- Modify: `crates/mochi-domain/src/accounting.rs`, only if `AccountVenue` parsing of `BYBIT_*` is missing.
- Test: `crates/mochi-server/tests/bybit.rs`, which runs the Bybit plugin in process with the `test-seams` source and the fake.

**Interfaces:**
- The routes per ruling 14. The connect input validates `fields` against the plugin manifest's `credential_fields`: each must be present and non-empty, and no others are allowed.
- `key_refusal`:
  - picks the text for `account_mode_issue` (the Bybit texts are below);
  - is otherwise unchanged.
- `ExchangeStatus` gains `canTransfer: bool`.
- The connect answer carries `warnings: string[]`, which is empty for OKX.
- Bybit sessions:
  - start the Bybit plugin on demand and register the account engine;
  - reconnect saved Bybit keys on unlock through every connect check, never armed;
  - when unlocking finds a saved Bybit key without its plugin, show "Needs the Bybit plugin", as for OKX.

Texts (new, so they are not OKX texts):
- `This Bybit account is not a Unified Trading Account. MochiPrep trades Bybit perpetuals only in a Unified Trading Account.`
- `Set this Bybit account's margin mode to Isolated Margin first. MochiPrep does not support cross or portfolio margin on Bybit.`
- `This key can transfer funds out of this account. MochiPrep never transfers, but anyone holding the key could.`

Steps:
- [ ] **Write the tests:**
  - `bybit_connect_demo`, `bybit_withdraw_key_refused`, `bybit_transfer_key_warns`;
  - `bybit_cross_margin_refused`, `bybit_hedge_refused`, `bybit_classic_refused`;
  - `bybit_unknown_order_resolved_by_lookup`, `bybit_stop_replaced_before_cancel`;
  - `bybit_saved_key_reconnects_disarmed`;
  - `okx_routes_unchanged`: the existing OKX route tests pass untouched.
- [ ] **Implement, then run** `cargo test --workspace`.
- [ ] **Commit:** `Connect and trade Bybit accounts through the Bybit plugin`.

### Task 7: Quotes, candles and instruments per exchange

**Files:**
- Modify: `crates/mochi-server/src/runtime/{live_feed.rs,plugin_feed.rs,execution.rs,agents.rs,agent_cycle.rs,mod.rs,plugins.rs}` and `crates/mochi-server/src/routes/{market.rs,instruments.rs}`.

**Interfaces:**
- `LiveFeeds`: a map from `ExchangeId` to `Arc<dyn LiveFeed>`.
  - OKX's feed is the one the paper engine and replay use, exactly as today.
  - Bybit's feed exists while the Bybit plugin runs.
- An exchange engine's `get_quote` reads its own exchange's feed.
- The agent cycle reads the quote and candles for an agent's account from that account's exchange. An agent on a symbol its exchange does not list is skipped, and the reason is recorded.
- The Bybit registry is filled per ruling 7.
- Live quotes for the web carry `exchange`: absent means OKX, so today's events are unchanged. The chart for a Bybit account's position uses Bybit quotes.
- Idle shutdown per ruling 13.

Steps:
- [ ] **Write the tests:**
  - `bybit_refusal_uses_bybit_quotes`;
  - `bybit_agent_reads_bybit_candles`;
  - `unknown_symbol_skipped_with_reason`;
  - `paper_still_uses_okx`;
  - `bybit_plugin_stops_when_idle`.
- [ ] **Implement, then run** `cargo test --workspace`.
- [ ] **Commit:** `Give each exchange its own quotes, candles and instruments`.

### Task 8: Web

**Files:**
- Modify: `packages/shared/src/domain.ts`, `apps/web/src/components/{ExchangeCard.tsx,ExchangesCard.tsx,trading.tsx}`, the agent account picker, and their tests.

**Interfaces:**
- The connect dialog is built from the selected exchange's manifest: its credential fields, its environments, and its own notes:
  - OKX keeps its exact texts.
  - Bybit says: "Use a Unified Trading Account with Isolated Margin and one-way mode. Demo Trading needs a key created in Bybit Demo Trading."
- The card lists every installed exchange. Each one gets a Connect button.
- The badges are `Bybit Demo` and `Bybit`.
- The transfer warning shows on the row.
- The trailing-stop control is hidden on Bybit accounts.

Steps:
- [ ] **Write the vitest cases:**
  - the dialog renders Bybit's two fields and no passphrase;
  - the OKX dialog is unchanged;
  - the transfer warning shows;
  - the trailing control is hidden for Bybit.
- [ ] **Run** `pnpm typecheck`, `pnpm test` and `pnpm build`.
- [ ] **Commit:** `Connect Bybit from Settings`.

### Task 9: Catalog, release, dev and memory

**Files:**
- Modify: `.github/workflows/{build.yml,release.yml}`, `scripts/{plugins-catalog.mjs,dev.mjs,measure-memory.mjs}` and their tests.
- Modify: `crates/mochi-server/src/runtime/catalog.rs`, only if it assumes OKX.

**Steps:**
- [ ] **Release builds.** Each build leg builds, packages and, on release, signs `bybit-<triple>.mochiplugin`. `plugins.json` lists it.
- [ ] **Dev and memory scripts.** `pnpm dev` installs both dev-signed plugins. `measure:memory` reports the Bybit plugin when it starts. The gates do not change.
- [ ] **Run** `node --test "scripts/*.test.mjs"`.
- [ ] **Commit:** `Build, sign and list the Bybit plugin`.

### Task 10: Docs

**Steps:**
- [ ] **`docs/EXCHANGES.md`:** add a Bybit appendix.
  - Setup: UTA, Isolated Margin, one-way mode, a key with Contract Trade only and no Withdraw, and Demo Trading first.
  - What differs from OKX: no trailing stops, and the transfer warning.
  - An UNCONFIRMED list:
    - every ruling marked unverified above;
    - attached-leg linkage;
    - the id emulation;
    - lookup windows;
    - demo endpoints;
    - and the plain statement "never run against Bybit Demo or a real account".
- [ ] **`AGENTS.md`:** add `mochi-bybit` and `mochi-exchange-bybit` to Layout, and Bybit to the intro sentence ("OKX and Bybit").
- [ ] **README:** add the same two changes.
- [ ] **Commit:** `Document Bybit`.

### Task 11: Verify, review, PR

- [ ] **Run every check:**
  - `cargo test --workspace`;
  - `cargo clippy --workspace --all-targets -- -D warnings`;
  - `cargo fmt --check`;
  - `pnpm build`, `pnpm typecheck` and `pnpm test`;
  - `node --test "scripts/*.test.mjs"`;
  - `pnpm test:e2e`;
  - `pnpm measure:memory`.
- [ ] **Review:** a whole-branch review, then CodeRabbit against `dev`; fix the findings.
- [ ] **Publish:** check the GitHub login, push, and open a ready-for-review PR to `dev`. Its body lists the rulings, the UNCONFIRMED list and what was not verified.
