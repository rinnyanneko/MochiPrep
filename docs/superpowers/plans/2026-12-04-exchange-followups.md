# Binance Follow-ups from PR #34 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close the five follow-ups PR #34 (the Binance plugin) left open:
- (D) rebuild unprotected-fill warnings however old;
- (E) key leverage brackets by environment;
- (C) keep a retryable record when a fill-stop rollback cannot be written;
- (B) retire a crossed stop as soon as its position is seen gone;
- (A) add the owner-approved exception that places once more a fill stop Binance never received.

**Architecture:**
- The engine changes are in `crates/mochi-exchange/src/engine/{mod.rs,protection.rs}`.
  - C reuses the in-memory proof of non-dispatch (`UnsentOrder`) that `retire()` already hands to the runtime.
  - A adds one step to `reconcile_protection_pass`. It is gated on two not-found lookups and on facts this engine holds in memory.
- D adds one store query (`PaperStore`/`LiveRows`). `rebuild_unprotected` uses it instead of reading the newest 500 orders.
- E keys the server runtime's bracket map by `(ExchangeId, Environment)`. Engines and account-aware checks then get their own environment's specs.

**Tech Stack:** Rust (tokio, rusqlite), `mochi_decimal::Dec`. Engine tests run against the fake OKX dressed as Binance (`crates/mochi-okx/tests/unattached.rs`, venue name `TESTX`). Server tests use the fake Binance (`crates/mochi-server/tests/binance.rs`).

**Spec:**
- Items A–E as deferred in PR #34.
- The owner's decision of 2026-12-04 on A: allow a fresh stop under a new id after a confirmed not-found past recvWindow + 60 s.
- `AGENTS.md`, "Rules that must not bend".
- For vocabulary: `docs/EXCHANGES.md` (the Binance appendix and "The stop after the fill") and `docs/superpowers/plans/2026-12-03-exchange-binance-phase-3.md`.

## Global Constraints

- Money and sizes are `mochi_decimal::Dec`, never `f64`.
- Every row change that must be atomic goes through one `rows.transaction`.
- Never resend after an unknown outcome. The only exception is Task 5's, under its exact conditions.
- Every new exchange order passes `pre_trade_refusal`.
- Exits and protective stops stay possible when disarmed.
- Comments explain why. No placeholder code for other exchanges.
- Build output goes to `CARGO_TARGET_DIR=C:/mt`, never into this Nextcloud-synced folder.
- Stored reason texts are matched as text. Once one has been written, it is never reworded without migrating it.
- Do not push, open a PR or merge. The phase workflow (CodeRabbit, push, PR as `rinnyanneko`) runs after all tasks.

## Findings that shaped the plan

- **A, as first worded, is unsound.**
  - The plugin signs a Binance request when its session worker dequeues the call (`crates/mochi-plugin-sdk/src/serve.rs:336-361`). That can be after the core's 30 s timeout (`crates/mochi-plugin-host/src/venue.rs:28`).
  - So "65 s after the send" can still be inside the request's recvWindow.
  - The plan counts from the first not-found answer instead. Lookups on the same worker are answered strictly after the place, so that is a safe start.
- **B: Binance reports no position identity.**
  - The adapter's `position_id` is just the symbol (`crates/mochi-binance/src/adapter.rs:1242-1246`), so a stored identity column would hold nothing Binance can confirm.
  - The real bug: a stop refused as already crossed checks its position only after a fresh-quote gate (`protection.rs:3269-3305`). A close followed by a same-side reopen during stale quotes then lets the old stop's exit land on the new position.
- **C: both rollbacks always fail in production.**
  - The two rollbacks are `send_fill_stops` on `SessionRetired` and `resolve_crossed_stop`.
  - `retire_exchange_session` removes the session before it retires the engine, and the store then drops the rollback write (`crates/mochi-server/src/runtime/execution.rs:240-250, 413-416`).
- **Existing gap, not fixed here:** fill stops themselves do not pass `pre_trade_refusal`. Only entries (`engine/mod.rs:1471`) and the crossed-stop exit (`protection.rs:3372`) do. This is flagged to the owner.

## Decisions (mine; the owner can overrule)

- **D1 (A): when the wait starts.** `FILL_STOP_REPLACE_AFTER_MS = 5_000 + 60_000` counts from the first not-found answer this engine received for the row, not from the send. Placing the stop again needs a second not-found at least that long after the first.
- **D2 (A): which stops are eligible.** Only a stop row this engine instance wrote (`row.created_at >= self.started_at`). After a restart or reconnect it is never placed again, because the previous plugin worker may still hold the request.
- **D3 (A): at most once per fill.** The new row's id is `{entry}:fill:{new_id}:again:sl`, and an `:again` row is never placed again. The old row stays Canceled with the reason `"{venue} has no record of this algo; placed again under a new id"`.
- **D4 (A): failed lookups.** A lookup error or unknown answer records nothing and fails the sync, like every lookup in the pass. Nothing is placed again.
- **D5 (B): no schema change.** A crossed stop is retired on the first sync that sees its position gone or turned, ahead of the quote gate, using the existing reasons. The closes this cannot see go in `EXCHANGES.md`: within one sync interval, or while MochiPrep is down.
- **D6 (C): the proof before the write.** Fill-stop sends and crossed re-place sends stage an `UnsentOrder` before their store write. `send_stop` hands it off atomically with the dispatch check (`handoff_algo`). The engine's rollback writes are removed, so the proof is the only owner of the restore.
- **D7 (D): store query wording.** The new query takes the engine's reason texts as parameters, so mochi-store owns no engine wording. No index or migration.
- **D8 (E): brackets by environment.**
  - `exchange_brackets` is keyed by `(ExchangeId, Environment)`.
  - Engines, `assert_tradable_on`/`assert_exit_on` and the agents' bracket checks use the account's environment.
  - The shared listing and the web's pending list keep the stricter of both environments.
  - Refusal texts:
    - Live: "{name} has not reported {symbol}'s leverage brackets for real-money accounts yet. Reconnect a real-money {name} account to read them."
    - Demo: "{name} has not reported {symbol}'s leverage brackets for Demo accounts yet. Reconnect a {name} Demo account to read them."
- **D9 (A): keeping the wait in step with recvWindow.** `pub const FILL_STOP_REPLACE_AFTER_MS` lives in `mochi_exchange::engine`. A test in `crates/mochi-binance/tests/client.rs` checks it against `RECV_WINDOW`.
- **Task order:** D, E, C, B, A. A goes last because it changes a rule that must not bend, and it builds on C's `handoff_algo`.

## Review Focus

1. **A stop placed again while the first request could still land**, because the wait was measured from the send. Pinned by `unattached_lost_stop_wait_counts_from_the_first_miss` (Task 5).
2. **A stop placed again that an earlier engine sent** (after a restart or reconnect). Pinned by `unattached_lost_stop_from_before_a_restart_is_not_placed_again` (Task 5).
3. **A new stop or crossed exit landing on a position that was seen closed and then reopened.** Pinned by `unattached_lost_stop_not_placed_again_once_its_position_was_seen_closed` (Task 5) and `unattached_crossed_stop_retired_when_its_position_closes_without_a_fresh_quote` (Task 4).
4. **The proof staged after the write, or never handed off.** Pinned by `unattached_fill_stop_unsent_at_retirement_is_kept_for_the_runtime` and `unattached_crossed_resend_unsent_at_retirement_is_kept_for_the_runtime` (Task 3), plus the existing `unattached_market_entry_stop_in_same_call`.
5. **Exits blocked on a pair whose bracket only the other environment read.** Pinned by `binance_live_exit_allowed_on_pair_only_demo_read` (Task 2).

---

### Task 1: Rebuild unprotected-fill warnings however old (item D)

**Files:**
- Modify: `crates/mochi-core/src/paper/store.rs` (~130, after `find_orders_by_exchange_ids`): the new trait method.
- Modify: `crates/mochi-store/src/paper.rs` (~707): the implementation.
- Modify: `crates/mochi-store/tests/paper_carried.rs` (~340): the delegate in `AuditedStore`.
- Modify: `crates/mochi-exchange/src/engine/mod.rs`: the method in `LiveRows` (~118) and its delegate in `impl LiveRows for Rows` (~246).
- Modify: `crates/mochi-exchange/src/engine/protection.rs` (~3095-3131): use it in `rebuild_unprotected`, and hoist the closing reasons into a constant.
- Test: `crates/mochi-store/tests/paper_store.rs`, `crates/mochi-okx/tests/unattached.rs`.
- Docs: `docs/EXCHANGES.md:314`.

**Interfaces:**
- Produces, with the same signature on `PaperStore` and `LiveRows`:
  ```rust
  /// The rows a restart rebuilds unprotected-fill reports from, however old: per symbol and
  /// side, the newest CANCELED stop-loss leg (type STOP_MARKET, close_position) whose reason is
  /// one of `closed_reasons` or starts with one of `closed_prefixes`, and every row whose id
  /// contains `fill_tag` and ends in ":sl" created strictly after that leg's updated_at (every
  /// such row where there is none). Newest first (created_at, then rowid), like list_orders.
  fn list_fill_stop_history(&self, account_id: &str, fill_tag: &str,
      closed_reasons: &[&str], closed_prefixes: &[&str]) -> Result<Vec<Order>, StoreFailure>;
  ```
- Produces, in `protection.rs`: `const CLOSED_WITH_POSITION_PREFIXES: [&str; 2] = ["Stop loss canceled: the position", "Stop loss canceled: position changed side"];`. The `closed_with_position` closure reuses it.
- Consumes: `FILL_STOP_TAG`, `POSITION_CLOSED`, `REMOVED`.

- [ ] **Step 1: Write the failing store test** `list_fill_stop_history_reads_past_the_last_close` in `paper_store.rs`.
  Build these rows on account `a1` with the existing fixtures. Columns left blank use the fixture defaults.

  | id | symbol | side | type | close_position | status | reason | created_at | updated_at |
  |---|---|---|---|---|---|---|---|---|
  | `e1:fill:s1:sl` | BTCUSDT | SELL | STOP_MARKET | true | REJECTED | | 100 | 100 |
  | `e0:sl` | BTCUSDT | SELL | STOP_MARKET | true | CANCELED | "Position closed" | 50 | 150 |
  | `e2:fill:s2:sl` | BTCUSDT | SELL | STOP_MARKET | | REJECTED | | 200 | |
  | `e3:fill:s3:sl` | BTCUSDT | BUY | STOP_MARKET | | REJECTED | | 90 | |
  | `e4:fill:s4:sl` | ETHUSDT | SELL | STOP_MARKET | | REJECTED | | 10 | |
  | `e5:sl` | ETHUSDT | SELL | STOP_MARKET | | CANCELED | "Stop loss canceled: the position is no longer present" | 1 | 5 |
  | `e2` | BTCUSDT | BUY | LIMIT (an entry) | | | | 199 | |

  Also add `x:fill:s9:sl` on account `a2`.

  Call the query with `":fill:"`, `&["Position closed", "Removed"]` and `&["Stop loss canceled: the position", "Stop loss canceled: position changed side"]`, then:
  ```rust
  assert_eq!(ids, ["e2:fill:s2:sl", "e3:fill:s3:sl", "e0:sl", "e4:fill:s4:sl", "e5:sl"]);
  ```
- [ ] **Step 2: Write the failing engine test** `unattached_report_survives_a_restart_past_500_newer_orders` in `unattached.rs`.
  1. Set `reject_next_algo = Some(Refusal::new("51000","Parameter error"))` and call `place_order(order())`.
  2. Take `let before = h.unprotected().expect("reported")`.
  3. Insert 600 orders straight through `h.store.0.lock().unwrap().0.insert_order`. Each is a clone of the entry with id and client id `old-{n}`, status CANCELED, and `created_at = START + 10_000 + n`.
  4. Run `let h = h.restart(); h.advance(1); h.sync().await;` and then:
  ```rust
  assert_eq!(h.unprotected(), Some(before));
  ```
- [ ] **Step 3: Run the tests and confirm they fail.**
  - `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-store --test paper_store list_fill_stop_history` fails to compile (no such method).
  - `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-okx --test unattached unattached_report_survives_a_restart_past_500` fails (`None` where `Some` is expected).
- [ ] **Step 4: Implement.**
  - The SQL is one query. A CTE computes `MAX(updated_at)` per `(symbol, side)` over the matching closing legs. Match prefixes with `substr(reject_reason,1,length(?))=?`. Union in the fill-stop rows (`instr(id, ?) > 0 AND substr(id, -3) = ':sl'`) that are newer than their `(symbol, side)` close. Build the placeholders from the slice lengths.
  - `rebuild_unprotected` calls the new query instead of `list_orders(&account_id, RECENT_ORDERS)`. In its doc comment, replace the "newest RECENT_ORDERS rows" paragraph with "however old".
  - `EXCHANGES.md:314` becomes: "After a restart these records are rebuilt from every stored fill stop written since that pair's position last closed, however old."
- [ ] **Step 5: Run the tests and confirm they pass.** Both commands above pass, and so do `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-okx --test unattached` and `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-store`.
- [ ] **Step 6: Commit.** Message: `Rebuild unprotected-fill warnings from every fill stop since the last close`.

### Task 2: Leverage brackets per environment (item E)

**Files:**
- Modify: `crates/mochi-server/src/runtime/mod.rs`
  - the field (~569);
  - `note_brackets` (~1073);
  - `refresh_exchange_registry` (~1029);
  - the new `environment_specs` and `awaits_brackets_in` (near ~897 and ~996);
  - `account_specs` (~900);
  - `assert_tradable_on` and `assert_exit_on` (~1441-1463);
  - the `not_tradable_on` text (~956).
- Modify: `crates/mochi-server/src/runtime/execution.rs`
  - `ActorStore` (~395-426) gains `environment`;
  - `exchange_engine` (~181) gains `environment: Environment`;
  - its caller (~848).
- Modify: `crates/mochi-server/src/runtime/exchange.rs`
  - ~548 becomes `note_brackets(&exchange, environment, brackets)`;
  - ~592, the `exchange_engine` call.
- Modify: `crates/mochi-server/src/runtime/agents.rs` (~343-347) and `agent_execution.rs` (~506): use `awaits_brackets_in` with the account's environment.
- Test: `crates/mochi-server/tests/binance.rs`.
- Docs: `docs/EXCHANGES.md:324`.

**Interfaces:**
- `exchange_brackets: HashMap<(ExchangeId, Environment), HashMap<String, exchange::Bracket>>`.
- `pub(super) fn note_brackets(&mut self, exchange: &ExchangeId, environment: Environment, read: Vec<(String, exchange::Bracket)>)`: merges with `Bracket::stricter`, within that environment only.
- `fn merged_brackets(&self, exchange: &ExchangeId) -> HashMap<String, Bracket>`: folds both environments with `stricter`. `refresh_exchange_registry` uses it, so the shared registry does not change.
- `pub fn environment_specs(&self, exchange: &ExchangeId, environment: Environment) -> Vec<InstrumentSpecification>`:
  - For OKX, or a listing that is not partial, it equals `exchange_specs(exchange)`.
  - Otherwise it starts from `known_specs(exchange)`. Each spec's `max_leverage` and `maintenance_margin_rate` are re-derived from that symbol's raw spec in `exchange_listings`, then completed only from `exchange_brackets[(exchange, environment)]` through `complete_spec`.
  - A pair left incomplete keeps `0` and `""`, so `pre_trade_refusal` refuses entries on it and allows exits.
- `pub(super) fn awaits_brackets_in(&self, exchange: &ExchangeId, environment: Environment, symbol: &str) -> bool`: true when `awaits_brackets(exchange, symbol)` is true, or when the listing is partial and `symbol`'s spec in `environment_specs` is incomplete.
- `ActorStore::run` uses `runtime.environment_specs(&exchange, environment)`. `account_specs` uses the account's `(exchange, environment)`.

- [ ] **Step 1: Write the failing test** `binance_live_pair_waits_for_a_live_bracket_read` in `binance.rs`:
  ```rust
  let w = World::with(|s| { s.brackets.remove("SOLUSDT"); }).await;
  let (status, live) = w.connect("BINANCE_LIVE", false).await; assert_eq!(status, 200, "{live}");
  let live = live["id"].as_str().unwrap().to_string();
  assert_eq!(w.send("POST", &format!("/api/exchange/binance/{live}/arm"),
      Some(json!({"confirmation": "TRADE REAL MONEY"}))).await.0, 200);
  w.binance.state().brackets.insert("SOLUSDT".into(), vec![json!({"bracket":1,"initialLeverage":75,
      "notionalCap":10_000,"notionalFloor":0,"maintMarginRatio":0.005,"cum":0.0})]);
  w.connect_demo().await;
  let shared = w.spec("SOLUSDT").await.expect("the shared listing is complete");
  assert_eq!((shared.max_leverage, shared.maintenance_margin_rate.as_str()), (75, "0.005"));
  let (status, answer) = w.send("POST", "/api/orders", Some(json!({"accountId": live,
      "clientOrderId":"sol-live","symbol":"SOLUSDT","side":"BUY","type":"MARKET","quantity":"1",
      "leverage":3,"stopLoss":"140"}))).await;
  assert_eq!((status, answer), (400, json!({"error":
      "Binance has not reported SOLUSDT's leverage brackets for real-money accounts yet. Reconnect a real-money Binance account to read them."})));
  assert!(w.requests("POST", ORDER).is_empty());
  let (live_lev, demo_lev) = w.rt.call(|r| {
      let b = ExchangeId::binance(); let lev = |e| r.environment_specs(&b, e).into_iter()
          .find(|s| s.symbol == "SOLUSDT").unwrap().max_leverage;
      (lev(Environment::Live), lev(Environment::Demo)) }).await.unwrap();
  assert_eq!((live_lev, demo_lev), (0, 75));
  ```
  Use the crate's real constructor for the Binance id, and the file's real helpers for a Demo connect and a spec read; the names above are assumptions.

  Add `binance_live_exit_allowed_on_pair_only_demo_read`, following the setup of `binance_pending_pair_position_can_close` (`binance.rs:1149`). The Live account holds a SOLUSDT position, and only a Demo connect completes SOL. Its close answers 200 and sends one reduce-only order.
- [ ] **Step 2: Run the tests and confirm they fail.** `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-server --test binance binance_live_` fails: first a compile error, then a 200 where 400 is expected.
- [ ] **Step 3: Implement the interfaces above.**
  - `two_accounts_keep_safer_bracket` must stay green unchanged, because the shared spec is still the stricter one.
  - Rewrite the "Leverage brackets" bullet in `EXCHANGES.md` to say:
    - brackets are kept per environment;
    - a Demo read never makes a pair tradable for a real-money account, nor tightens one, and the reverse also holds;
    - the pair list in the web still uses the stricter of both.
- [ ] **Step 4: Run the tests and confirm they pass.** `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-server --test binance` passes, then all of `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-server`.
- [ ] **Step 5: Commit.** Message: `Key Binance leverage brackets by environment`.

### Task 3: Keep the unsent-stop record when the rollback cannot be written (item C)

**Files:**
- Modify: `crates/mochi-exchange/src/engine/mod.rs`
  - `Unsent` (~459) gains a variant;
  - `UnsentOrder::id` (~480) and `finalize` (~487);
  - the new `handoff_algo`, next to `handoff_order` (~772).
- Modify: `crates/mochi-exchange/src/engine/protection.rs`
  - `send_fill_stops` (~2952-3016): stage before the write transaction, and delete the rollback block (2983-3013);
  - `send_stop` (~3029): `check_dispatch()?` becomes `handoff_algo(&row.id)?`;
  - `resolve_crossed_stop` (~3326-3341): stage `Unsent::Deferred { original: unsent, marker: row-as-saved }` before `self.save`, and delete `*row = unsent; self.save(..)`.
- Test: `crates/mochi-okx/tests/unattached.rs`. Add a store wrapper and an `engine_with_store` helper beside `engine_over`.

**Interfaces:**
- `Unsent::FillStop { written: Box<Order>, prior: Box<Order>, stop: Box<Order> }`, with `id()` returning `&stop.id`.
- `finalize` for `FillStop` runs in one transaction. It acts only if both hold:
  - the stop row equals `stop`, or equals `stop` as a lookup expired it (Canceled, `algo_not_arrived(venue)`, its own `updated_at`);
  - the pending row (`written.id`) equals `written`.
- When both hold, `finalize`:
  - saves the stop as Rejected, with reason `EngineError::SessionRetired.to_string()` and `updated_at = now`;
  - saves `prior`;
  - returns `Some(stop row)`.
- Otherwise it changes nothing and returns the current stop row.
- `pub(super) fn handoff_algo(&self, id: &str) -> Result<(), EngineError>`: runs `dispatch.check()?`, then, under the same lock, clears `staged_order` if its id is `id`. It has no arming check, because protection must stay possible when disarmed.

- [ ] **Step 1: Add the test store `Retiring`.** It mirrors `ActorStore`.
  - Fields:
    - `local: Arc<Local>`;
    - `trigger: Mutex<Option<Box<dyn Fn(&SqlitePaperStore) -> bool + Send>>>`;
    - `engine: Mutex<Weak<ExchangeEngine>>`;
    - `retired: Mutex<Vec<UnsentOrder>>`;
    - `refused: AtomicBool`.
  - `run`: if `refused` is set, drop the work unrun. Otherwise run it on `local`. Then, if the trigger holds, set `refused`, take the trigger, and extend `retired` with `engine.retire()`.
  - `refusal()`: returns `Some("retired")` once `refused` is set.
- [ ] **Step 2: Write the failing test** `unattached_fill_stop_unsent_at_retirement_is_kept_for_the_runtime`.
  1. Set `rest_limit_orders = true`, place `limit()`, then call `partially_fill_resting("0.1")`.
  2. Set the trigger:
     ```rust
     |s| s.list_orders(ACCOUNT, 50).unwrap().iter().any(|r| r.id.contains(":fill:") && r.status == OrderStatus::Open && r.exchange_order_id.is_none() && r.reject_reason.is_none())
     ```
  3. Run `advance(1)`, then:
     ```rust
     assert!(h.engine.sync().await.is_err());
     assert_eq!(h.post_count("order-algo"), 0);
     let retired = take(retired);
     assert_eq!(retired.len(), 1);
     ```
  4. Finalize the record against the `Local` rows at `START + 2000`. The stop row:
     ```rust
     assert_eq!(stop.status, OrderStatus::Rejected);
     assert_eq!(stop.reject_reason.as_deref(), Some(EngineError::SessionRetired.to_string().as_str()));
     ```
  5. The pending row `{entry}:sl` has `filled_quantity == "0"`, status Open and `reject_reason == Some(PENDING_STOP)`.
  6. Start a new engine over the plain `Local`, then `advance(1)` and sync. `algo_placed().len() == 1`, with `sz "0.1"` and `slTriggerPx "74000"`, and `unprotected()` is `None`.
- [ ] **Step 3: Write the failing test** `unattached_crossed_resend_unsent_at_retirement_is_kept_for_the_runtime`.
  1. Set `reject_next_algo = Some(Refusal::new("51279","TP/SL would trigger at once"))`, place `order()`, and keep the fill stop's id.
  2. Trigger: that row's reason starts with `"Awaiting confirmation: deferred sl submission started"`.
  3. `advance(1)`. The sync is an error, `post_count("order-algo") == 1`, and `retired.len() == 1`.
  4. After finalize the row has reason `CROSSED`, status Open, `created_at == START` and `exchange_order_id == None`.
- [ ] **Step 4: Run the tests and confirm they fail.** `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-okx --test unattached unsent_at_retirement` fails (`retired.len()` is 0).
- [ ] **Step 5: Implement as above.**
  - In `send_fill_stops`, the order is: `check_dispatch`, then `stage_order(FillStop{…})` held as `_staged`, then the write transaction, then `send_stop`.
  - If the transaction finds that another session moved the row, return as today. The guard drops the proof.
- [ ] **Step 6: Run the tests and confirm they pass.**
  - The two new tests pass.
  - All of `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-okx` passes. `protection.rs` exercises `stage_order`'s single-submission `debug_assert`.
  - `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-server --test binance` passes.
- [ ] **Step 7: Commit.** Message: `Keep an unsent fill stop's restore with the session's retirement record`.

### Task 4: Retire a crossed stop once its position is seen gone (item B, reshaped)

**Files:**
- Modify: `crates/mochi-exchange/src/engine/protection.rs`: `submit_deferred_stop` (~2864-2876) and `resolve_crossed_stop` (~3261-3305).
- Test: `crates/mochi-okx/tests/unattached.rs`.
- Docs: `docs/EXCHANGES.md:312`, plus a new bullet under Limits.

**Interfaces:**
- New `fn crossed_position_gone(&self, row: &Order, snapshot: &PositionSnapshot) -> Option<&'static str>`. It reads the pass's `snapshot.open`, with no extra venue read, and returns:
  - `Some("Stop loss canceled: position changed side")` when the isolated position is on the other side;
  - `Some("Stop loss canceled: the position is no longer present")` when there is no position and `now - row.updated_at >= POSITION_MISSING_MS`;
  - `None` otherwise.
- `submit_deferred_stop` calls it for `STOP_CROSSED` rows, before the `writes.submit_deferred()` gate.
  - The `maintain_algos` gate (~3813) still applies, so a read-only pass writes nothing.
  - On `Some(reason)` it calls `self.close_row(row, reason)`. `CLOSED_WITH_POSITION_PREFIXES` already matches both reasons, so a restart does not rebuild a report for that row.
- `resolve_crossed_stop` keeps its own re-check after it reads fresh positions.

- [ ] **Step 1: Write the failing test** `unattached_crossed_stop_retired_when_its_position_closes_without_a_fresh_quote`.
  1. Set `reject_next_algo` to the crossed refusal, call `place_order(order())`, and keep the stop's id.
  2. Make the quote stale and close the position, then sync:
     ```rust
     *h.quote_ts.lock().unwrap() = Some(START);
     let position = h.okx.state().position.take();
     h.advance(11); h.sync().await;
     ```
  3. The row is Canceled with reason `"Stop loss canceled: the position is no longer present"`.
  4. Reopen the position with a fresh quote and sync again:
     ```rust
     h.okx.state().position = position; *h.quote_ts.lock().unwrap() = None;
     *h.last.lock().unwrap() = "73900".into(); h.advance(1); h.sync().await;
     ```
  5. Only the entry was placed, so no market exit landed on the reopened position:
     ```rust
     assert_eq!(h.okx.state().placed.len(), 1);
     assert_eq!(h.post_count("order-algo"), 1);
     ```
- [ ] **Step 2: Run the test and confirm it fails.** `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-okx --test unattached crossed_stop_retired_when` fails (`placed.len()` is 2).
- [ ] **Step 3: Implement as above, and update the docs.**
  - `EXCHANGES.md:312` gains: "A stop waiting for that quote is dropped as soon as a sync sees its position closed or turned, even while no fresh quote arrives."
  - Add under Limits: "Binance reports no position identity. A position closed and reopened on the same side between two syncs (5 seconds), or while MochiPrep is not running, looks like the same position, and a late stop or a crossed stop's exit can then apply to the new one. Both are reduce-only, so they can only reduce it."
- [ ] **Step 4: Run the tests and confirm they pass.** `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-okx --test unattached` passes.
- [ ] **Step 5: Commit.** Message: `Drop a crossed fill stop once its position is seen gone, quote or not`.

### Task 5: Place a never-received fill stop once more (item A, owner exception)

**Files:**
- Modify: `crates/mochi-exchange/src/engine/mod.rs`
  - `pub const FILL_STOP_REPLACE_AFTER_MS: i64 = 65_000;` near line 44, re-exported from `engine`;
  - `ExchangeEngine.started_at: i64`, set in `new` from `(deps.now)()` (~428, ~671);
  - new `State` fields (~415-424):
    - `not_found_at: HashMap<String, i64>` (row id → the first not-found answer this engine got);
    - `absent_at: HashMap<(String, PositionSide), i64>` (inst id and side → the latest pass that saw no position on that side);
    - `not_replaced: HashSet<String>`.
- Modify: `crates/mochi-exchange/src/engine/protection.rs`
  - constants (~72-81): `const PLACED_AGAIN_TAG: &str = ":again";` and `fn stop_placed_again(venue: &str) -> String { format!("{venue} has no record of this algo; placed again under a new id") }`;
  - the open-row loop (~3837): when `remote.is_none()`, the exchange id is empty and `is_fill_stop(row)`, record `not_found_at.entry(id).or_insert(self.now())`;
  - after the open-row loop (~3889, before `refresh_readback` returns): the new step `replace_lost_fill_stops`;
  - `rebuild_unprotected` (~3169): add `OrderStatus::Canceled if why == stop_placed_again(name) => continue`.
- Test: `crates/mochi-okx/tests/unattached.rs`. Rewrite `unattached_dropped_stop_is_never_resent` (607-635) and add the tests below.
- Test: `crates/mochi-binance/tests/client.rs`.
- Docs: `AGENTS.md:75`; `docs/EXCHANGES.md` :311-316, :353 (item 6) and :356 (item 9), plus a new UNCONFIRMED item.

**Interfaces:**
- `async fn replace_lost_fill_stops(&self, rows: &[Order], snapshot: &PositionSnapshot, registry: &Registry, at: i64) -> Result<(), EngineError>`. It runs only when `writes.maintain_algos()` holds and `venue.capabilities().attached_protection` is false.
- **Record absences.** For every symbol of an `is_fill_stop_id` row in `rows`, and each `PositionSide` not held there, `absent_at.insert((inst, side), at)`.
- **Candidates.** An `is_fill_stop(row)` row qualifies when all of these hold:
  - status Canceled with `reject_reason == algo_not_arrived(venue)`;
  - an empty exchange id;
  - no `PLACED_AGAIN_TAG` in its id;
  - `created_at >= self.started_at`;
  - not in `not_replaced`.
- **For each candidate**, call `lookup_algo(&row.id).await?`. An error propagates (D4).
  - On `Some(_)`: remove the row from `not_found_at` and leave it to the strays logic.
  - On `None`: take `t = self.now()`.
    - With no `not_found_at` entry, insert `t` and continue.
    - If `t - first < FILL_STOP_REPLACE_AFTER_MS`, continue.
    - Otherwise the stop is confirmed absent.
- **When confirmed:**
  1. If `absent_at[(inst, closing position side)] >= row.created_at + POSITION_MISSING_MS`, add the row to `not_replaced` and continue.
  2. Build the new row with `protection_row(format!("{entry}{FILL_STOP_TAG}{}{PLACED_AGAIN_TAG}:sl", (deps.new_id)("stop")), &source_of(row), Leg::Sl, &Protection{stop_loss: row.trigger_price.clone(), ..None}, now)`.
  3. Check it against `pre_trade_refusal`:
     ```rust
     let prepared = self.prepare(&new.account_id, &new.client_order_id).await?;
     if let Some(_) = self.pre_trade_refusal(&new, held.get(inst).map(|h| h.side), &prepared)? { not_replaced.insert; continue; }
     ```
  4. Run `check_dispatch()?`, then `stage_order(Unsent::FillStop{…})` from Task 3. Its `written` and `prior` are the old row as it will be saved and as it is now.
  5. In one transaction, only if the old row is unchanged: save it with reason `stop_placed_again(venue)` and `updated_at = now`, and insert the new row.
  6. `send_stop(&mut new, registry)`, then remove the row from `not_found_at`.

- [ ] **Step 1: Write the failing tests** in `unattached.rs`.
  1. Rewrite the existing never-resent test as `unattached_lost_stop_placed_again_once_after_two_misses`.
     - Set `drop_next_algo_request = true`, `place_order(order())`, and keep `old = fill_stops[0].id`.
     - `advance(30); sync; advance(30); sync;` Then:
       - `post_count("order-algo") == 1`;
       - the old row's reason is `Some("TESTX has no record of this algo")`;
       - `unprotected() == Some("The stop loss for a fill never reached TESTX")`.
     - `advance(65); sync;` Then:
       - `post_count("order-algo") == 2` and `fill_stops(&entry).len() == 2`;
       - the new row's id ends with `":again:sl"`, and it is Open with an exchange id;
       - the old row is Canceled with reason `"TESTX has no record of this algo; placed again under a new id"`;
       - the last `algo_placed()` has `algoClOrdId == to_algo_cl_ord_id(&new.id)`, which differs from the old one's, with `sz "0.2"`, `slTriggerPx "74000"`, `side "sell"` and `reduceOnly true`.
     - `advance(5); sync;` gives `stop_loss() == Some("74000")` and `unprotected() == None`.
     - `advance(200); sync;` leaves `post_count` at 2.
  2. `unattached_lost_stop_wait_counts_from_the_first_miss`:
     - Set `algo_lookup_down = true` before `drop_next_algo_request = true` and `place_order`.
     - `advance(61); assert!(h.engine.sync().await.is_err());` then set `algo_lookup_down = false`.
     - `advance(1); sync;` (the first miss, at +62) and `advance(60); sync;` (+122): `post_count == 1`.
     - `advance(6); sync;` (+128): `post_count == 2`.
  3. `unattached_lost_stop_not_placed_again_while_lookups_fail`:
     - Drop, place, `advance(60); sync;`, then set `algo_lookup_down = true`.
     - `advance(65); assert!(h.engine.sync().await.is_err()); assert_eq!(post_count, 1);`
     - Set `algo_lookup_down = false`; `advance(1); sync;` gives `post_count == 2`.
  4. `unattached_lost_stop_from_before_a_restart_is_not_placed_again`:
     - Drop, place, `let h = h.restart();`, then `advance(60); sync;` four times.
     - `post_count == 1` and `unprotected() == Some("The stop loss for a fill never reached TESTX")`.
  5. `unattached_lost_replacement_is_not_placed_a_third_time`:
     - Drop, place, `advance(60); sync;`, set `drop_next_algo_request = true` again, and `advance(65); sync;` gives `post_count == 2`.
     - Then `advance(60); sync;` four times: `post_count == 2` and `unprotected() == Some("The stop loss for a fill never reached TESTX")`.
  6. `unattached_lost_stop_not_placed_again_once_its_position_was_seen_closed`:
     - Drop, place, `advance(60); sync;`, then `let p = h.okx.state().position.take(); advance(1); sync;`.
     - `h.okx.state().position = p; advance(65); sync;` gives `post_count == 1`.
  7. `unattached_lost_stop_placed_again_while_disarmed`:
     - `h.armed.store(false, SeqCst)` after `place_order`.
     - Drop, `advance(60); sync; advance(65); sync;` gives `post_count == 2`.
  8. In `crates/mochi-binance/tests/client.rs`, `fill_stop_wait_is_recv_window_plus_a_minute`. Adjust the path to how `RECV_WINDOW` is exported:
     ```rust
     assert_eq!(mochi_binance::client::RECV_WINDOW.parse::<i64>().unwrap() + 60_000, mochi_exchange::engine::FILL_STOP_REPLACE_AFTER_MS);
     ```
- [ ] **Step 2: Run the tests and confirm they fail.**
  - `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-okx --test unattached lost_` fails: tests 1, 2, 3 and 7 see one POST where two are expected. Tests 4, 5 and 6 already pass and guard against regressions.
  - `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-binance --test client fill_stop_wait` fails to compile.
- [ ] **Step 3: Implement as specified, and update the docs.**
  - `AGENTS.md:75` becomes: "Never resend an order after an unknown outcome: resolve it by lookup. The one exception, approved by the owner on 2026-12-04: a Binance fill's stop that this session sent, which two lookups by its client id find does not exist, the second at least recvWindow (5 s) plus 60 s after the first, may be placed once more under a new client id (`FILL_STOP_REPLACE_AFTER_MS`); never after a timeout or a failed lookup, never twice. Every exchange order (OKX, Bybit and Binance), that one included, passes `pre_trade_refusal` (`crates/mochi-exchange/src/engine/refusal.rs`)."
  - `EXCHANGES.md:316`: replace the sentence with the same exception in user words. Add to :313 that such a fill's warning clears once the new stop is in force.
  - `EXCHANGES.md:353`: a crossed re-placement still reuses its `clientAlgoId`; only a stop Binance never received gets a new one.
  - New UNCONFIRMED item: "Binance answers a lookup of an algo it never received with does-not-exist, and an algo it accepted is visible to that lookup within 65 seconds; otherwise the stop could be placed twice."
- [ ] **Step 4: Run the tests and confirm they pass.**
  - `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-okx --test unattached` passes.
  - These existing tests stay green unchanged: `unattached_stop_lost_across_a_restart_is_reported`, `unattached_crossed_stop_resend_gets_a_fresh_lookup_window` and `unattached_expiry_raced_by_a_retirement_is_not_reported`.
  - These also pass: `CARGO_TARGET_DIR=C:/mt cargo test -p mochi-binance`, `-p mochi-server --test binance`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`.
- [ ] **Step 5: Commit.** Message: `Place a fill stop Binance never received once more, under a new id (owner exception)`.
