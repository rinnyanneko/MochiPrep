# Staged trailing stop, phase 1 (paper) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On paper and replay accounts, a position can hold 1 to 5 trailing stops, set by an agent on entry or by the owner in the protection dialog.

**Architecture:** A requested stage (`StagePlan`) has a start that may be relative to the entry; a resting stage (`TrailingStage`) has a plain activation price. One module, `mochi-core/src/staged.rs`, turns the first into the second and derives the fixed stop, and the risk engine, paper engine and routes all call it. Each resting stage is its own `TRAILING_STOP_MARKET` order row. Exchange accounts refuse stages until phase 2.

**Tech Stack:** Rust (axum, rusqlite, serde), `mochi_decimal::Dec`, React + vitest.

**Spec:** `docs/superpowers/specs/2026-12-22-staged-trailing-stop-design.md`

## Global Constraints

- Accounting uses `mochi_decimal::Dec`, never `f64` or `rust_decimal`.
- Golden fixtures in `crates/golden` are not regenerated. Every new JSON field is left out when unset.
- With the setting off, prompts stay byte for byte as they are.
- Constants: at most 5 stages; size 10 to 100 percent; fixed stop at 1.1 times the stage 1 callback; small profit 10% of the stage 1 callback distance.
- Round-trip cost is `2 * (takerFeeRate + slippageBps / 10000)` of the entry price, as `risk.rs` already computes it.
- Interface text goes through `t`/`tn`/`msg` with English keys, and every file in `apps/web/src/locales` gets it. Backend text stays English.
- Never claim simulated results predict real ones. Comments explain why.
- Rust only: no Node backend change. `CARGO_TARGET_DIR` must be outside Nextcloud.
- PR goes to `dev`. CodeRabbit runs locally before the push.

## Review Focus

- The fixed stop is edited after a partial stage filled: the other stages keep their best price and quantity, and the filled stage does not come back. (Task 3)
- One quote gaps past several triggers: the total closed equals the position and nothing opens the other way. (Task 3)
- A limit entry fills long after the decision: `BREAKEVEN` comes from the fill price. (Task 3)
- An account's limits have "Trail instead of take profit" on while the agent uses stages: the agent can still open positions. (Task 4)
- An agent without the setting sends PROTECT on a position whose stages were set by hand: the stages stay. (Task 6)

---

### Task 1: Types and derived prices

**Files:**
- Modify: `crates/mochi-domain/src/accounting.rs`
- Create: `crates/mochi-core/src/staged.rs`; Modify: `crates/mochi-core/src/lib.rs`
- Test: unit tests in `staged.rs`

**Interfaces (produces):**

```rust
// mochi-domain. JSON of start: null | "BREAKEVEN" | "102.5"
pub enum StageStart { AtOnce, Breakeven, Price(String) }
pub struct StagePlan { pub kind: TrailingKind, pub callback: String, pub size_pct: u32, pub start: StageStart }
pub struct TrailingStage { #[serde(flatten)] pub spec: TrailingStopSpec, pub size_pct: u32 }
pub struct TrailingStageView { #[serde(flatten)] pub view: TrailingStopView, pub size_pct: u32, pub quantity: String }
pub struct StagedExit { pub count: u32, pub exact: bool }
// JSON: {kind, stages: [{callback, sizePct, start: null | "BREAKEVEN" | number}]}
pub struct AiTrailingStages { pub kind: TrailingKind, pub stages: Vec<AiTrailingStage> }

// mochi-core::staged
pub const MAX_STAGES: usize = 5;
pub fn round_trip_cost(entry: &Dec, fees: &PaperAccountConfig) -> Result<Dec, CoreError>;
pub fn fixed_stop(side: PositionSide, entry: &Dec, first: &StagePlan, tick: &Dec) -> Result<Dec, CoreError>;
pub fn breakeven_start(side: PositionSide, entry: &Dec, first: &StagePlan, cost: &Dec, tick: &Dec) -> Result<Dec, CoreError>;
pub fn resolve(side: PositionSide, entry: &Dec, plans: &[StagePlan], cost: &Dec, tick: &Dec) -> Result<Vec<TrailingStage>, CoreError>;
/// Why an agent's stages are refused: the count, then the spec's rules for any number.
pub fn agent_refusal(side: PositionSide, entry: &Dec, plans: &[StagePlan], exit: &StagedExit, cost: &Dec, tick: &Dec) -> Result<Option<String>, CoreError>;
```

New fields, all `default` and skipped when empty: `Protection.trailing_stages: Vec<TrailingStage>`, `OrderRequest.trailing_stages` and `Order.attached_trailing_stages: Vec<StagePlan>`, `Order.trailing_stage: Option<u32>`, `Order.trailing_size_pct: Option<u32>`, `PositionView.trailing_stages: Vec<TrailingStageView>`, `AiDecisionData.trailing_stages: Option<AiTrailingStages>`, `RiskSettings.staged_trailing_exit: Option<StagedExit>`, `SizedTrade.stop_loss: Option<String>`. Give struct literals elsewhere the empty value.

- [ ] **Step 1: Write the failing tests** in `staged.rs`. `plans()` is SPREAD 2 / 100% / at once, 1.2 / 50% / `BREAKEVEN`, 0.5 / 100% / 105; cost 0.12; tick 0.01.
  - `derives_the_specs_example`: long from 100 gives fixed stop `97.8`, breakeven start `102.32`, and `resolve` gives activations `[None, 102.32, 105]`.
  - `mirrors_a_short`: short from 100 with a target of 95 gives `102.2` and `97.68`.
  - `a_ratio_starts_where_the_trigger_locks_the_profit`: ratio 0.02 from 100; `trailing_trigger` at the start is at least `100 + 0.12 + 0.2`, long; at most `100 - 0.32`, short.
  - `rounds_away_from_the_entry`: tick 0.5 gives `97.5` and `102.5`.
  - `refuses_what_the_rules_forbid`: one case each, asserting `Some(reason)`: 2 stages with `{3, exact}`; 4 with `{3, up to}`; stage 1 at 50%; stage 1 with a start; equal callbacks; a start not beyond the one before; a price start before breakeven; 100% in the middle; 5%. `{3, up to}` with 1 and with 3 stages gives `None`.
  - `stage_start_json`: the three JSON forms round-trip; `Protection` without stages serializes exactly as before.
- [ ] **Step 2: Run** `cargo test -p mochi-core staged`. Expected: does not compile, `staged` is missing.
- [ ] **Step 3: Implement** the types and functions. Callback limits and the start's side reuse `validate_trailing`; refusal texts name the stage, such as `stage 2 callback must be smaller than stage 1`.
- [ ] **Step 4: Run** `cargo test -p mochi-domain -p mochi-core`. Expected: all pass, goldens included.
- [ ] **Step 5: Commit** `Add staged trailing stop types and derived prices`.

### Task 2: Storage

**Files:** Create `crates/mochi-store/migrations/027_trailing_stages.sql` (use the next free number if taken); Modify `crates/mochi-store/src/lib.rs`, `crates/mochi-store/src/paper.rs`; Test: `crates/mochi-store/tests/paper_recovery.rs`

**Interfaces:** Consumes the new `Order` fields. Produces columns `trailing_stage INTEGER`, `trailing_size_pct INTEGER`, `attached_trailing_stages TEXT` (JSON), all nullable.

- [ ] **Step 1: Write the failing test** `stage_columns_survive_reopen`: insert an order with stage 2, 50% and two attached plans, reopen the file, and assert the order read back is equal; an order inserted without them reads `None`, `None` and an empty list.
- [ ] **Step 2: Run** `cargo test -p mochi-store stage_columns`. Expected: FAIL, the fields read back empty.
- [ ] **Step 3: Implement** the migration, the insert, update and read.
- [ ] **Step 4: Run** `cargo test -p mochi-store`. Expected: PASS.
- [ ] **Step 5: Commit** `Store trailing stop stages`.

### Task 3: Paper engine

**Files:** Modify `crates/mochi-core/src/paper/{engine,protection,market,fills,types,views}.rs`; Test: create `crates/mochi-store/tests/paper_stages.rs`, with the setup helpers of `paper_engine.rs`

**Interfaces:** Consumes `staged::{resolve, round_trip_cost}`. `set_protection` accepts `Protection.trailing_stages`; `protection_of` and `PositionView` return them in stage order.

Rules the tests pin:
- `trailing_stop` and `trailing_stages` together are refused with `INVALID_PROTECTION`.
- An entry's plans are resolved in `fill_order` against the position's entry price after the fill.
- A partial stage's quantity is fixed when its row is made (floored to the step) and it closes `min(quantity, position)`. A 100% stage closes whatever the position holds.
- `replace_protection` matches stages by number and `same_trailing` plus size, and leaves a matched row untouched instead of cancelling and recreating it.
- A stage below the minimum quantity is not placed. A row for it is recorded as `Rejected` with `Stage {n} is below the minimum size`, so the decision's orders show it.

- [ ] **Step 1: Write the failing tests**
  - `the_specs_table`: zero fees and slippage, breakeven start given as the price 102.32; for peaks 100, 102.32, 104 and 105 followed by a slow fall in 0.01 steps, realized PnL per unit is `-2`, `0.72`, `2.4`, `4.5`.
  - `breakeven_uses_the_fill_price`: a limit entry decided at 100 and filled at 99 starts stage 2 at the start derived from 99.
  - `a_gap_through_every_stage_closes_once`: from a peak of 105 to a quote of 90, the filled quantities sum to the position, it is closed, no order is open and no opposite position exists.
  - `editing_the_stop_keeps_the_stages`: after stage 2 filled, `set_protection` with the stages read from `protection_of` and a new stop keeps the row ids and `trailing_extreme` of stages 1 and 3, and stage 2 does not return.
  - `changing_one_stage_restarts_only_it`.
  - `stages_resume_after_reopen`: each `trailing_extreme` is kept.
  - `an_odd_step_and_a_tiny_position`: 0.03 with step 0.01 gives stage 2 `0.01`; 0.01 places stages 1 and 3 and rejects stage 2.
  - `several_partial_stages`: 100/30/30/100 close 30%, 30%, then the rest.
  - `both_kinds_of_trailing_are_refused`.
- [ ] **Step 2: Run** `cargo test -p mochi-store --test paper_stages`. Expected: FAIL, stages are ignored.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test -p mochi-core -p mochi-store`. Expected: PASS, `paper_scenarios` unchanged.
- [ ] **Step 5: Commit** `Hold several trailing stops on a paper position`.

### Task 4: Risk engine

**Files:** Modify `crates/mochi-core/src/risk.rs`, `crates/mochi-server/src/runtime/agent_execution.rs` (`effective_risk`); Test: `crates/mochi-core/tests/golden_risk.rs`, unit test beside `effective_risk`

**Interfaces:** Consumes `staged::{agent_refusal, fixed_stop, round_trip_cost}`. Adds `RiskInput.stages_unavailable: Option<String>` (skipped when `None`). Produces check id `staged-exit`, label `Staged trailing exit`, and `SizedTrade.stop_loss` holding the derived stop.

- [ ] **Step 1: Write the failing tests**
  - `staged_entry_is_sized_by_the_derived_stop`: the quantity, risk amount and liquidation check equal those of the same decision with that number as its `stopLoss` and the setting off; `sized.stop_loss` is the derived stop.
  - `staged_entry_refusals`: a missing `trailingStages`; a `stopLoss`, `takeProfit` or `trailingStop` present; a refusal from `agent_refusal`; `stages_unavailable` set. Each fails `staged-exit`.
  - `stages_without_the_setting_are_refused`, on HOLD too.
  - `staged_protect_only_tightens_the_stop`: tighter passes; looser, null, and any take profit, trailing stop or stages are refused.
  - `an_account_trailing_rule_yields_to_stages`: agent staged and account `trail_instead_of_take_profit` gives effective settings with stages on and the other off.
- [ ] **Step 2: Run** `cargo test -p mochi-core --test golden_risk staged`. Expected: FAIL.
- [ ] **Step 3: Implement.** The derived stop replaces `decision.stop_loss` before the existing stop checks. `effective_risk` takes stages from the agent only.
- [ ] **Step 4: Run** `cargo test -p mochi-core` and `cargo test -p mochi-server effective_risk`. Expected: PASS.
- [ ] **Step 5: Commit** `Check and size staged entries`.

### Task 5: Prompt

**Files:** Modify `crates/mochi-ai/src/prompt.rs`, `crates/mochi-ai/src/lib.rs`; Test: `crates/mochi-ai/tests/parity.rs` or the unit tests of `prompt.rs`

**Interfaces:** Produces `pub fn with_staged_exit(system: String, exit: Option<&StagedExit>) -> String`. `position_json` adds `trailingStages` when the position has any.

- [ ] **Step 1: Write the failing tests:** `None` returns the input unchanged; `{3, exact}` contains `exactly 3 stages` and `{5, up to}` contains `1 to 5 stages`, both with the `trailingStages` key and `BREAKEVEN`; a position without stages gives the same payload as before; one with stages lists `sizePct`, `quantity`, `activationPrice` and `triggerPrice`.
- [ ] **Step 2: Run** `cargo test -p mochi-ai staged`. Expected: does not compile.
- [ ] **Step 3: Implement.** The rule text says: set `stopLoss`, `takeProfit` and `trailingStop` to null on LONG and SHORT because the stop is derived; the four stage rules; how `BREAKEVEN` works; PROTECT may only tighten `stopLoss`; size still comes from the risk engine.
- [ ] **Step 4: Run** `cargo test -p mochi-ai`. Expected: PASS, parity included.
- [ ] **Step 5: Commit** `Tell a staged agent how to set its stages`.

### Task 6: Server

**Files:** Modify `crates/mochi-server/src/validate.rs`, `validate/ai.rs`, `routes/orders.rs`, `runtime/{agent_cycle,agent_execution,execution,ai_api}.rs`; Test: `crates/mochi-server/tests/agents.rs`, `golden_validation.rs`, `runtime.rs`

**Interfaces:**
- Risk settings JSON: `stagedTrailingExit: {count: 1..5, exact: boolean}`, optional. Together with `trailInsteadOfTakeProfit: true` it is a 400.
- `PUT /api/positions/{account}/{symbol}/protection` accepts `trailingStages: StagePlan[] | null`, at most 5. Absent keeps the current stages, `null` or `[]` removes them. `BREAKEVEN` resolves against the position's entry price. A non-null `trailingStop` replaces the stages; both non-null is a 400.
- `Runtime::account_stages(&PaperAccount) -> bool`: true for paper only in this phase. Elsewhere, saving an agent or a protection with stages is a 400: `Staged trailing stops are not available on {exchange} yet.`

- [ ] **Step 1: Write the failing tests**
  - `a_staged_agent_opens_with_every_stage`: the model's three-stage reply gives a position with the derived stop and three stages, and the decision record keeps `trailingStages`.
  - `a_staged_agent_multi_pair`: the same through the batch prompt.
  - `exact_and_up_to`: two stages are refused for `{3, exact}` and accepted for `{3, up to}`.
  - `protect_keeps_stages_set_by_hand`: an agent without the setting changes only the stop.
  - `protection_route_sets_keeps_and_removes_stages`: list, absent, `null`, both kinds, 6 rows, a 5% row, `BREAKEVEN`.
  - `an_exchange_account_refuses_stages`: agent save and protection route on an OKX account; nothing is sent to the fake exchange.
- [ ] **Step 2: Run** `cargo test -p mochi-server --test agents staged` and the other two filters. Expected: FAIL.
- [ ] **Step 3: Implement.** `act_for` sends `sized.stop_loss` when set. `target_protection` and `same_protection` carry stages. Both prompt call sites in `agent_cycle.rs` use `with_staged_exit`.
- [ ] **Step 4: Run** `cargo test -p mochi-server --no-fail-fast`. Expected: PASS.
- [ ] **Step 5: Commit** `Let agents and the protection route set stages on paper`.

### Task 7: Protection dialog

**Files:** Modify `packages/shared/src/domain.ts`, `apps/web/src/components/trading.tsx`, `apps/web/src/lib/protection.ts`, `apps/web/src/locales/*.json`; Test: `apps/web/test/protection.test.ts`, create `apps/web/test/protection-dialog.test.tsx`

**Interfaces:** Produces in `lib/protection.ts`: `type StageRow = { kind; callback: string; sizePct: string; start: 'NOW' | 'BREAKEVEN' | 'PRICE'; price: string }`, `rowsOf(position): StageRow[]`, `trailingChange(rows, before, canStage): { trailingStop?; trailingStages? }`, `lacksStop(stopLoss, rows): boolean`. Export `ProtectionDialog`.

- [ ] **Step 1: Write the failing tests**
  - `trailingChange`: unchanged rows give `{}`; one 100% row gives `trailingStop` and `trailingStages: null`; two rows give `trailingStages` and no `trailingStop`; no rows give both null; without `canStage` never a `trailingStages` key.
  - `lacksStop`: true with no stop and a 50% row, or a 100% row that starts later; false with a stop or a 100% row that starts at once.
  - Dialog: a paper position offers "Add trailing stop" up to 5 rows; an OKX position keeps today's single control; the warning shows and Save stays enabled; an edited row shows that it starts tracking again; the position row shows one badge per stage.
- [ ] **Step 2: Run** `pnpm --dir apps/web exec vitest run test/protection.test.ts test/protection-dialog.test.tsx`. Expected: FAIL.
- [ ] **Step 3: Implement**, with the existing `Field`, `Input` and `Segmented`, and add the text to every locale file.
- [ ] **Step 4: Run** `pnpm --dir apps/web exec vitest run` and `pnpm typecheck`. Expected: PASS, `catalog.test.ts` included.
- [ ] **Step 5: Commit** `Set several trailing stops in the protection dialog`.

### Task 8: Agent form, templates, docs

**Files:** Modify `apps/web/src/components/AgentTemplates.tsx`, `apps/web/src/pages/Agents.tsx`, the decision details in `trading.tsx`, locales, `docs/PAPER_ENGINE.md`, `docs/EXCHANGES.md`, `README.md`; Test: `apps/web/test/templates.test.ts`, `apps/web/test/wiring.test.tsx`

- [ ] **Step 1: Write the failing tests:** export then import keeps `stagedTrailingExit`; turning on "Staged trailing exit" sets `{count: 3, exact: true}` and turns off "Trail instead of take profit", and the reverse; choosing an exchange account turns it off and says it is paper only for now; a decision with stages lists each one.
- [ ] **Step 2: Run** the two test files. Expected: FAIL.
- [ ] **Step 3: Implement.** Hint text: `Closes in stages with several trailing stops. It changes how wins and losses are spread and does not promise better results.` The docs describe the rules, the constants and that exchange accounts do not have it yet.
- [ ] **Step 4: Run** the full checks: `cargo fmt --all --check`, `cargo clippy --workspace --exclude mochi-launcher --all-targets -- -D warnings`, `cargo test --workspace --exclude mochi-launcher --no-fail-fast`, `node --test scripts/*.test.mjs`, web `vitest run`, `pnpm typecheck`. Expected: all pass.
- [ ] **Step 5: Look at it.** With a throwaway data folder and a paper account, set three stages in the dialog, edit one, and create a staged agent. Never use the owner's installed app or data.
- [ ] **Step 6: Commit** `Offer the staged exit in the agent form and templates`.
