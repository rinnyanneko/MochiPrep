# Staged trailing stop, phase 2 (OKX) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A position on an OKX Demo Trading account can hold 1 to 5 trailing stops, set by an agent on entry or by the owner in the protection dialog. Real-money accounts still refuse them, with a reason, until the owner has done the Demo checks.

**Architecture:** In the exchange engine a stage is its own protection leg, `Leg::Stage(n)`, so everything keyed by leg (sync groups, read-back, edits, cleanup) keeps the stages apart. An entry's stages are deferred rows, sent after the fill in order, as its single trailing stop is today. The rules for stages set by hand move from the paper engine to `mochi-core::staged`, and both engines call them.

**Tech Stack:** Rust (axum, rusqlite, serde), `mochi_decimal::Dec`, React + vitest.

**Spec:** `docs/superpowers/specs/2026-12-22-staged-trailing-stop-design.md`

## Global Constraints

- Accounting uses `mochi_decimal::Dec`, never `f64` or `rust_decimal`.
- Never resend after an unknown outcome: resolve it by lookup. A refused stage is not sent again.
- The fixed stop goes with the entry. A change that weakens it is not acceptable in this work.
- Every exchange order passes `pre_trade_refusal`. Exits stay possible when disarmed.
- OKX only. Bybit and Binance declare no stages and behave exactly as before.
- With no stages, what is sent to every exchange, the prompts and the JSON stay as they are. Golden fixtures are not regenerated.
- At most 5 stages; size 10 to 100 percent.
- Interface text goes through `t`/`tn`/`msg`, in every file in `apps/web/src/locales`. Backend text stays English.
- Comments explain why. No placeholder code for other exchanges.
- PR goes to `dev`. CodeRabbit runs locally before the push.

## Review Focus

- The owner edits only the fixed stop while an agent's stages wait to be sent: the stages are still sent. (Task 4)
- The entry fills after the price has passed a stage's start: that stage tracks at once, and one whose start is still ahead waits. (Task 3)
- A stage's cancel fails, and a stage with the same number has replaced it: the old one is cancelled again and the other stages are left alone. (Task 2)
- An OKX plugin from before this version is installed: stages are refused, and nothing is sent. (Task 5)
- An account is switched from Demo to real money while its agent has the setting on: the entry is refused with the reason, not sent without stages. (Task 5)

---

### Task 1: The capability, and one place for the owner's stages

**Files:**
- Modify: `crates/mochi-plugin-protocol/src/manifest.rs` (`NativeProtection`), `crates/mochi-plugin-protocol/tests/wire.rs`, `docs/plugin-protocol.schema.json`, `docs/PLUGIN_PROTOCOL.md`
- Modify: `crates/mochi-exchange-okx/manifest.json`, `crates/mochi-exchange/src/venue.rs`, `crates/mochi-bybit/src/adapter.rs`, `crates/mochi-binance/src/adapter.rs`
- Modify: `crates/mochi-core/src/staged.rs`, `crates/mochi-core/src/paper/protection.rs`

**Interfaces (produces):**

```rust
// NativeProtection. Absent is false, and false is left out when written. OKX declares true.
pub trailing_stages: bool,

// mochi-core::staged
pub struct ByHand<'a> {
    pub side: PositionSide,
    pub entry: &'a Dec,
    pub last: &'a Dec,
    pub quantity: &'a Dec,
    pub current: &'a [TrailingStage],
    pub fees: &'a PaperAccountConfig,
    pub instrument: &'a InstrumentSpecification,
}
/// Ok(Err(reason)) is a refusal in the owner's words.
pub fn by_hand(on: &ByHand, plans: &[StagePlan]) -> Result<Result<Vec<TrailingStage>, String>, CoreError>;
```

- [ ] **Step 1:** In `wire.rs`, test that the 0.1.1 OKX, Bybit and Binance manifests decode with `trailing_stages == false`, that the current OKX one decodes with `true`, and that a manifest without the key is written back without it. Run `cargo test -p mochi-plugin-protocol`: fails to compile.
- [ ] **Step 2:** Add the field, the OKX declaration, the schema (written by the crate's own update switch) and one line in PLUGIN_PROTOCOL.md. Passes.
- [ ] **Step 3:** Move the body of the paper engine's `stages_by_hand` into `staged::by_hand`, texts unchanged, and call it from there. `cargo test -p mochi-core` and `cargo test -p mochi-server --test staged` pass unchanged.
- [ ] **Step 4:** `classify_protection_change` (`crates/mochi-core/src/protection_change.rs`) ignores stages, so a disarmed exchange account could drop them. Test, then add: every stage before must still be there after, each matched by its own stage of the same kind and start, with a callback no larger and a size no smaller; adding stages is safe; anything else needs arming. The golden cases, which have no stages, stay as they are.
- [ ] **Step 5:** Commit.

### Task 2: The engine keeps stages apart

**Files:**
- Modify: `crates/mochi-exchange/src/engine/protection.rs`, `crates/mochi-exchange/src/engine/views.rs`, `crates/mochi-exchange/src/engine/refusal.rs`
- Test: `crates/mochi-okx/tests/staged.rs` (new; the harness of `protection.rs` moves to `tests/common` if it can be shared without rewriting those tests)

**Interfaces (produces):** `Leg::Stage(u32)`; `Leg::trails(self) -> bool`; `leg_of` answers `Leg::Stage(n)` for a row with `trailing_stage`; `Leg::tag()` answers `stage{n}`; `SymbolProtection` holds each stage's row and trigger; `Protection.trailing_stages` and `PositionView.trailing_stages`/`ended_stages` are filled.

- [ ] **Step 1:** Tests, with rows and live algos put in place directly:
  - `stages_do_not_replace_each_other_on_sync`: three stages, two syncs, nothing cancelled, all three in the view with their size, quantity and trigger.
  - `only_an_older_row_of_the_same_stage_is_replaced`: a newer row of stage 2 leads to the cancel of the older stage 2 alone, again on the next sync when the cancel failed.
  - `a_partial_stage_that_triggered_leaves_the_others`: stage 2 is `effective` and the position halves; nothing is cancelled, `ended_stages` is `[{stage: 2, status: FILLED}]`, and stage 1's quantity is what is left.
  - `closing_the_position_cancels_every_stage`, by the two-miss rule.
- [ ] **Step 2:** Run them: they fail. Implement. A stage's row covers its group when its size is at least its percentage of the position. A triggered stage's row says `Triggered on {name}`, which the view reads as filled; `REJECTED` is refused.
- [ ] **Step 3:** All of `cargo test -p mochi-okx -p mochi-bybit -p mochi-binance -p mochi-exchange` passes. Commit.

### Task 3: An entry with stages

**Files:**
- Modify: `crates/mochi-exchange/src/engine/{mod,protection,refusal}.rs`
- Test: `crates/mochi-okx/tests/staged.rs`

**Interfaces (consumes):** `OrderRequest.trailing_stages: Vec<StagePlan>`, `staged::{resolve, round_trip_cost, stage_quantity}`.
**Produces:** deferred rows `{entry}:stage{n}`; `EngineError` text `INVALID_PROTECTION: trailing stages need a stop loss on the entry`.

- [ ] **Step 1:** Tests:
  - `an_entry_sends_its_fixed_stop_then_its_stages_in_order`: the order carries only the stop; then three `move_order_stop` algos of sizes 100, 50 and 100 percent, stage 2 from the break-even worked out from the real average price.
  - `a_refused_stage_is_shown_and_not_sent_again` and the others are sent.
  - `a_stage_without_an_answer_is_looked_up_never_resent`.
  - `a_stage_below_the_minimum_size_is_left_out`.
  - `a_start_the_price_has_passed_tracks_at_once` (Review Focus 2).
  - `a_partly_filled_then_canceled_entry_gets_stages_for_what_filled`.
  - `a_restart_between_stages_sends_only_the_rest`.
  - `stages_without_a_fixed_stop_are_refused_before_sending`, and with an exchange that declares no stages: `UNSUPPORTED_PROTECTION: … does not hold trailing stages`.
- [ ] **Step 2:** Run them: they fail. Implement in `build_order`, `record_deferred_protection` and `submit_deferred_protection`. The start and the size are worked out at sending, from the parent's plans and what is proven filled.
- [ ] **Step 3:** The four crates pass. Commit.

### Task 4: The owner's edits

**Files:**
- Modify: `crates/mochi-exchange/src/engine/protection.rs`
- Test: `crates/mochi-okx/tests/staged.rs`

**Interfaces (produces):** `ProtectionOrderOptions.stages: Option<Vec<StagePlan>>`. None keeps the stages, sent or waiting, unless the change sets a trailing stop; an empty list removes them.

- [ ] **Step 1:** Tests:
  - `stages_set_by_hand_are_placed_before_the_old_trailing_stop_is_cancelled`.
  - `editing_one_stage_leaves_the_others_alone`: one placement, one cancel.
  - `removing_the_stages_cancels_all_of_them`, only while the fixed stop covers the position.
  - `a_stop_edit_keeps_stages_that_wait_to_be_sent` (Review Focus 1).
  - `a_trailing_stop_replaces_the_stages`.
  - `a_refused_stage_in_an_edit_cancels_nothing`, and the failure's `after` lists what is in force.
  - `removing_stages_disarmed_is_refused`: `NOT_ARMED: this change increases risk`.
- [ ] **Step 2:** Run them: they fail. Implement. New stages are placed in order before anything is cancelled.
- [ ] **Step 3:** The four crates pass. Commit.

### Task 5: Open it on OKX Demo, and only there

**Files:**
- Modify: `crates/mochi-server/src/runtime/{agent_execution,ai_api,execution,plugins}.rs`, `crates/mochi-ai/src/prompt.rs`
- Test: `crates/mochi-server/tests/{okx_trading,bybit,agents}.rs`

**Interfaces (produces):** `Runtime::stages_refusal(&self, &PaperAccount) -> Option<String>`; `PluginConnectView.trailing_stages`, JSON `trailingStages`, left out when false. Texts:
- not held: `Staged trailing stops are not available on {exchange} yet.` (as today)
- real money: `Staged trailing stops are not available on real-money {exchange} accounts yet. They work on {exchange} Demo Trading.`

- [ ] **Step 1:** Tests: stages by hand and an agent with the setting work on an OKX Demo account; both are refused on a real one with the text above and nothing is sent; an installed plugin whose manifest lacks the key is refused as not held; the prompt calls an OKX stage with a trigger `tracking`.
- [ ] **Step 2:** Run them: they fail. Implement; every present caller of `account_stages` and `stages_unavailable` goes through `stages_refusal`.
- [ ] **Step 3:** `cargo test -p mochi-server -p mochi-ai` passes. Commit.

### Task 6: Web and docs

**Files:**
- Modify: `packages/shared/src/domain.ts`, `apps/web/src/lib/venue.ts`, `apps/web/src/components/{trading,AgentTemplates}.tsx`, `apps/web/src/pages/Agents.tsx`, `apps/web/src/locales/*.json`
- Modify: `docs/EXCHANGES.md`, `docs/PAPER_ENGINE.md`, `README.md`
- Test: `apps/web/test/`

**Interfaces (produces):** `supportsTrailingStages(venue, plugins): boolean`: paper, or a Demo account of an exchange whose plugin has `connect.trailingStages`.

- [ ] **Step 1:** Tests: true for `PAPER` and for `OKX_DEMO` with the key; false for `OKX_LIVE`, for `OKX_DEMO` with a manifest that lacks the key, and for Bybit and Binance. Before the plugin list loads, `OKX_DEMO` counts as true, or an open form would drop an agent's saved setting.
- [ ] **Step 2:** Implement. The agent form's hint for an account without stages becomes `Works only on paper accounts and OKX Demo Trading for now.`
- [ ] **Step 3:** EXCHANGES.md gets the five Demo checks from the spec as steps the owner can follow, marked unconfirmed, and says that real money waits for them.
- [ ] **Step 4:** `pnpm test` and `pnpm typecheck` pass. Commit.

### Task 7: The whole branch

- [ ] `cargo test --workspace`, `cargo clippy --workspace --all-targets`, `cargo fmt --check`, `pnpm test`, `pnpm typecheck`, `node --test "scripts/*.test.mjs"`.
- [ ] CodeRabbit; valid findings fixed.
- [ ] Push as `rinnyanneko` and open a ready-for-review PR to `dev`, saying that nothing has run against OKX itself.
