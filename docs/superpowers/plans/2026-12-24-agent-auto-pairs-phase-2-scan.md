# Agent auto pairs, phase 2 (the scan) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An agent saved with `autoPairs` scans its exchange when a scan is due, picks pairs that suit its strategy, drops the others, and then runs its normal cycle on what it has.

**Architecture:** A scan is a second kind of work in the agent actor, beside the cycle. It takes the agent's one `active` slot, does its network work off the actor in three steps (market, candles, model), and returns to the actor for every decision. What to look at and what to keep are pure functions, so they are tested without a runtime. The scan only changes the agent's pairs; orders still come from the cycle alone.

**Tech Stack:** Rust (tokio, serde, rusqlite), `mochi_decimal::Dec`.

**Spec:** `docs/superpowers/specs/2026-12-24-agent-auto-pairs-design.md`. Phase 1 (`market_summary`) is merged.

**Not here (phase 3):** the form, the card, the scan's entry in the Decisions list, Settings, translations, `packages/shared` types, README and roadmap. Until then AUTO can be turned on only through the API.

## Global Constraints

- The scan never places an order. Entries come only from the agent cycle, through the strict parser and the risk engine.
- Prices, spread, range and turnover are compared with `mochi_decimal::Dec`, never `f64`. Indicators stay `f64`, as in a cycle.
- AI output is untrusted: strict parse; a pick must be a pair that was offered; reasons are redacted, cut to 200 characters, and never put in a later prompt.
- Rows of the market summary are untrusted too: a row that does not parse, or a symbol that appears twice, is dropped, never guessed.
- Contract specs come from the exchange's own list, never from the summary.
- With `autoPairs` absent, stored agents, API answers and prompts are byte for byte what they are now.
- Filter: crypto; at least 10,000,000 USDT in 24 h; (ask - bid) / mid at most 0.0005; listed at least 30 days, an unknown date is too new.
- Shortlist: the 15 most traded, then the 10 of the rest with the widest (high - low) / open, then the agent's current pairs that passed and are missing.
- `maxPairs` 1 to 10; `scanHours` 1, 4, 12 or 24. The model is asked for at most `maxPairs` + 5.
- Live paper accounts only. Not in the replay, not offline.
- No key, header or credential in a scan record, a log or an error. Backend text is English. Comments explain why.
- Server builds and tests run with `-j 4`; more parallel links ran this machine out of memory.
- PR to `dev`. CodeRabbit locally before the push; the publishing GitHub login must be `rinnyanneko`.

## Calls made here, where the design says nothing

- **An edit makes a scan due** when it changes `maxPairs`, `exclude`, the strategy or the timeframe. Another name or risk limit does not cost a scan. A shorter `scanHours` brings the next scan forward.
- **Moving to another account** starts over with no pairs: the old ones were chosen for the other account.
- **`maxPairs` lowered below what the agent has:** with no free slot, pairs it does not hold are dropped without asking the model, so there are never more than the maximum.
- **Every candle request failed** is a failed scan, not "nothing suitable": the pairs stay.
- **Binance with no leverage limits known** (no key was ever connected) is a failed scan that says so, since otherwise it would look like an exchange with no suitable pair.
- **After three failures** each further one waits a full interval, until a scan succeeds.
- **A stopped scan** keeps a record, since its model call may have cost money. It changes nothing else.
- **Anthropic's reply cap goes from 2,048 to 4,096 tokens for every request**, not only a scan's. It is
  a ceiling, so a normal decision costs what it did; the prompts do not change.

## Review Focus

- The network is down for candles but the market answered: the agent keeps its pairs. (Task 5)
- Two agents on one account scan at the same moment and want the same pair: one gets it, the other its next pick. (Task 5)
- A failed scan is still due: the cycle after it must not start another scan at once. (Task 5)
- A pair the agent added is also one the owner wants: adding it in Settings keeps it. (Task 3)
- An agent has no pairs: nothing takes an empty string for a pair (Arena, chat replies, position watch, registry). (Task 1)

## Files

| File | Holds |
| --- | --- |
| `crates/mochi-store/migrations/031_auto_pairs.sql` | the column and the table |
| `crates/mochi-store/src/rows.rs`, `ai.rs` | `AutoPairs`, the agent row, `Agent::set_pairs` |
| `crates/mochi-store/src/pair_scans.rs` (new) | scan records |
| `crates/mochi-server/src/validate/ai.rs`, `runtime/ai_api.rs` | the API's settings and the rules for saving them |
| `crates/mochi-server/src/runtime/agent_pairs.rs` (new) | which list entries an agent added, and taking them out again |
| `crates/mochi-server/src/runtime/pair_scan/shortlist.rs` (new) | pure: the filter, the shortlist, what the picks change |
| `crates/mochi-server/src/runtime/pair_scan/mod.rs` (new) | the scan's steps on the actor, its record, its failures |
| `crates/mochi-ai/src/scan_prompt.rs` (new) | the scan's prompts and the leaving rule |
| `crates/mochi-server/src/agent_parse.rs` | `parse_picks` |
| `crates/mochi-server/tests/pair_scan.rs` (new) | the scan through the runtime |

---

### Task 1: Storage, and an agent with no pairs

**Files:**
- Create: `031_auto_pairs.sql`, `crates/mochi-store/src/pair_scans.rs`; Modify: `crates/mochi-store/src/lib.rs` (migration list, module), `rows.rs`, `ai.rs`
- Modify: `runtime/position_watch.rs` (`pairs`), `runtime/arena.rs`, `runtime/integrations/commands/{read,confirm}.rs`
- Modify: every `rows::Agent { .. }` literal (`ai_api.rs`; tests `agents.rs`, `okx_trading.rs` twice, `support/exchange_harness.rs`): `auto_pairs: None`
- Test: `crates/mochi-store/tests/migrations.rs`, the test module of `pair_scans.rs`, `crates/mochi-server/tests/pair_scan.rs`

**Interfaces:**
- Produces, in `mochi_store::rows`:
  - `Agent::auto_pairs: Option<AutoPairs>`, last before `status`, left out of JSON when `None`.
  - `AutoPairs { max_pairs: u32, scan_hours: u32, exclude: Vec<String>, next_scan_at: Option<i64>, failures: u32, leaving: Vec<String>, problem: Option<String> }`, camelCase, the last four with serde defaults. `next_scan_at: None` means due now; `problem` is why the last scan failed.
  - `Agent::set_pairs(&mut self, Vec<String>)`: sets `symbols`, and `symbol` to the first or `""`.
  - `insert_pair_scan(&Connection, &Value)`, `list_pair_scans(&Connection, agent_id: &str, limit: usize) -> Result<Vec<Box<RawValue>>, StoreError>` (newest first), `pair_scan_cost(&Connection, agent_id: &str) -> Result<Option<f64>, StoreError>` (summed as `decision_stats` sums).

- [ ] **Step 1: Write the failing store tests**

`an_auto_agent_may_have_no_pairs`: insert an agent with `auto_pairs: Some(..)`, `symbol: ""`, `symbols: vec![]`; `get_agent` gives `symbols == []` and the same `AutoPairs`. `an_agent_without_auto_still_falls_back_to_its_symbol`: a row with `symbols='[]'` and `auto_pairs` NULL reads as `["BTCUSDT"]`, and its JSON has no `autoPairs` key.

`deleting_an_agent_deletes_its_scans` and `scan_costs_are_summed`: costs `"0.01"`, null and `"0.02"` sum to `0.03`; an agent with no scan gives `None`.

In `migrations.rs`, as the test beside `030_template_risk_level.sql`: an agent stored before 031 reads the same after it, with `auto_pairs` `None`.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p mochi-store -- auto scan`
Expected: does not compile, no field `auto_pairs`

- [ ] **Step 3: Implement**

```sql
-- AUTO pairs: the agent's settings and scan state as JSON. NULL: the owner picks its pairs.
ALTER TABLE agents ADD COLUMN auto_pairs TEXT;
-- One record per scan. Deleted with its agent.
CREATE TABLE pair_scans (
  id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  ts INTEGER NOT NULL,
  body TEXT NOT NULL
);
CREATE INDEX pair_scans_agent ON pair_scans (agent_id, ts);
```

`agent_from_row`, `symbols_json` and `position_watch::pairs` fall back to `symbol` only when `auto_pairs` is `None`. `delete_agent` deletes the scans in its transaction. Arena adds `pair_scan_cost` to the agent's AI cost and leaves `decision_count` alone.

- [ ] **Step 4: Write the failing server test**, then make it pass

`an_agent_with_no_pairs_is_shown_everywhere` in `tests/pair_scan.rs`: with such an agent stored, `GET /api/agents` and `GET /api/arena` answer 200 with `"symbols": []`, and no exchange registry holds a pair named `""`. In the chat command tests: the agent's pair field reads `AUTO`, and `AUTO: BTCUSDT, ETHUSDT` with two pairs. An empty field would make Discord refuse the whole reply. One helper gives that text: `pub(super) fn pairs_text(agent: &rows::Agent) -> String` in `commands/mod.rs`, used at the five places that join `agent.symbols`.

- [ ] **Step 5: Run the crates' tests**

Run: `cargo test -p mochi-store` and `cargo test -j 4 -p mochi-server`
Expected: PASS

- [ ] **Step 6: Commit** ("Store an agent that chooses its own pairs")

---

### Task 2: Saving the settings

**Files:**
- Modify: `crates/mochi-server/src/validate/ai.rs`, `crates/mochi-server/src/runtime/ai_api.rs`
- Test: `crates/mochi-server/tests/ai_validation.rs`, `crates/mochi-server/tests/pair_scan.rs`

**Interfaces:**
- Consumes: `AutoPairs`, `Agent::set_pairs`.
- Produces: `AgentInput::auto_pairs: Option<AutoPairsInput { max_pairs: u32, scan_hours: u32, exclude: Vec<String> }>`; `Runtime::auto_pairs_refusal(&self, account: &PaperAccount) -> Option<String>`.

- [ ] **Step 1: Write the failing validation tests**

`auto_pairs_settings_are_bounded`: `{"maxPairs":5,"scanHours":4,"exclude":["DOGEUSDT"]}` passes, and `exclude` may be left out (then empty). Refused: `maxPairs` 0, 11 and 2.5; `scanHours` 2; a repeated or malformed `exclude` symbol; more than 100 of them; an unknown key, `nextScanAt` included, since the state is not the browser's to set. With `autoPairs` set, `symbols` may be missing or empty and is not used; `null` or a missing `autoPairs` needs `symbols` as today.

- [ ] **Step 2: Write the failing API tests** (live paper account on a feed whose `has_market_summary` is true)

`a_new_auto_agent_starts_without_pairs_and_due`: `symbols == []`, `symbol == ""`, `autoPairs.nextScanAt` null. `switching_to_auto_keeps_the_pairs_until_the_scan`: from `["BTCUSDT"]`, still `["BTCUSDT"]`, due. `an_edit_makes_a_scan_due_only_when_it_matters`: with `nextScanAt` set to `T`, a new name keeps `T`; a new strategy, timeframe, `maxPairs` or `exclude` gives null; `scanHours` 24 to 1 gives at most now + 1 h. `moving_an_auto_agent_starts_it_over`: no pairs, no `leaving`, due. `turning_auto_off_takes_the_pairs_sent`: `symbols` from the body, no `autoPairs`.

`auto_is_refused_where_it_cannot_work`, 400 with exactly:

| Account | Text |
| --- | --- |
| Demo or real | `AUTO pairs work only on live paper accounts for now` |
| replay | `AUTO pairs do not work in the replay, which holds only the pairs you chose` |
| offline | `AUTO pairs need live market data, which is turned off (MOCHIPREP_OFFLINE=1)` |
| plugin without the request | `Update the OKX plugin: this version cannot list the whole market` |
| plugin missing | `needs_plugin(&exchange)` |

- [ ] **Step 3: Run them to see them fail**, then implement

`auto_pairs_refusal` asks OKX's feed `has_market_summary()`; for another exchange, its manifest's `feed.market_summary`, since its feed may not run yet. `create_agent` and `update_agent` call it when `auto_pairs` is set, and check `symbols` against the account only when it is not. `update_agent` also calls `forget_pairs` for pairs that go, as today.

- [ ] **Step 4: Run** `cargo test -j 4 -p mochi-server --test ai_validation --test pair_scan --test agents --test golden_validation`
Expected: PASS

- [ ] **Step 5: Commit** ("Save an agent's AUTO pairs settings")

---

### Task 3: Pairs an agent adds to a list

**Files:**
- Create: `crates/mochi-server/src/runtime/agent_pairs.rs`
- Modify: `runtime/mod.rs` (field, load at start, `remove_instrument`), `runtime/exchange_pairs.rs` (`PairList`, `remove_exchange_pair`), `runtime/exchange_sync.rs` (live tick), `routes/instruments.rs` (`available`, `add`, `add_on`)
- Test: the test module of `agent_pairs.rs`; `tests/pair_scan.rs` for the routes

**Interfaces:**
- Produces, on `Runtime`:
  - `take_pair(&mut self, exchange: &ExchangeId, spec: &InstrumentSpecification) -> Result<(), ApiError>`: nothing when the list has it; otherwise adds it as the owner's button does (`add_instrument`, `add_exchange_pair`) and marks it.
  - `keep_pair(&mut self, exchange: &ExchangeId, symbol: &str) -> Result<bool, ApiError>`: the owner wants it too; removes the mark, `true` if there was one.
  - `drop_unused_agent_pairs(&mut self)`.
  - `PairList::agent_added: Vec<String>` (`agentAdded`, left out when empty).
- The mark is the setting `instruments.agentPairs`: exchange id to symbols.

- [ ] **Step 1: Write the failing tests**

`a_pair_an_agent_added_leaves_when_nothing_uses_it`, on OKX and on another exchange: added and marked; stays while an agent has it, while a position is open on it, and while an order rests on it; gone, with its mark, once none does. `a_pair_the_owner_adds_too_stays`: `POST /api/instruments` on a marked pair answers 200 with its spec instead of "already added"; it is unmarked and survives `drop_unused_agent_pairs`. `a_marked_pair_can_still_be_added`: `GET /api/instruments/available` lists it, or the owner could not find it. `a_pair_already_listed_is_not_marked`. `an_unreadable_mark_list_removes_nothing`: startup goes on and nothing is taken out.

- [ ] **Step 2: Run them to see them fail**, then implement

`drop_unused_agent_pairs` uses `remove_exchange_pair`, whose own checks say what is in use; a refusal leaves the pair and its mark. It runs after a scan, and on the live tick at most once a minute, since every run reads the agents, positions and orders.

- [ ] **Step 3: Run** `cargo test -j 4 -p mochi-server --lib agent_pairs` and `--test pair_scan --test runtime --test bybit`
Expected: PASS

- [ ] **Step 4: Commit** ("Keep apart the pairs an agent added to a list")

---

### Task 4: What to look at, what to ask, what to keep

Pure code, no runtime.

**Files:**
- Create: `runtime/pair_scan/shortlist.rs`, `crates/mochi-ai/src/scan_prompt.rs`; Modify: `agent_parse.rs`, `crates/mochi-ai/src/{lib,remote}.rs`, `crates/mochi-ai/tests/remote.rs`
- Test: the modules' own test modules

**Interfaces:**
- Produces:

```rust
// shortlist.rs
pub(super) struct Candidate { pub symbol: String, pub last: String, pub spread_pct: String,
    pub change_24h_pct: String, pub range_24h_pct: String, pub turnover_24h: String, pub listed_days: i64 }
pub(super) struct Shortlist { pub market: usize, pub passed: usize, pub pairs: Vec<Candidate> }
/// `allowed`: what the rows cannot tell (crypto, tradable now, not excluded, no conflict).
pub(super) fn shortlist(rows: &[MarketSummary], current: &[String], now: i64, allowed: impl Fn(&str) -> bool) -> Shortlist;

pub(super) enum Change { Added, Kept, Leaving, Dropped, Skipped }   // SCREAMING_SNAKE_CASE
pub(super) struct PairChange { pub symbol: String, pub change: Change, pub reason: String }
pub(super) struct Settled { pub symbols: Vec<String>, pub leaving: Vec<String>, pub changes: Vec<PairChange> }
/// `take` is asked for each pick about to be used, held ones included: `Err` is why it cannot be.
pub(super) fn settle(current: &[String], held: &[String], ranked: &[Pick], max: usize,
    take: impl FnMut(&str) -> Result<(), String>) -> Settled;

// agent_parse.rs
pub struct Pick { pub symbol: String, pub reason: String }
pub struct Picks { pub ranked: Vec<Pick>, pub ignored: Vec<(String, &'static str)> }
pub fn parse_picks(text: &str, offered: &[String], limit: usize) -> Result<Picks, String>;

// mochi_ai
pub struct ScanPair { /* Candidate's fields */ pub trading: bool, pub holding: bool, pub indicators: IndicatorSnapshot }
pub fn build_scan_system_prompt(limit: usize) -> String;
pub fn build_scan_user_prompt(pairs: &[ScanPair], timeframe: Timeframe, free_slots: usize, strategy: &str) -> String;
pub fn with_leaving_pairs(system: String, leaving: &[String]) -> String;   // unchanged when empty
```

- [ ] **Step 1: Write the failing shortlist tests**

One row that passes (`last 100, bid 99.99, ask 100.01, open 95, high 110, low 90, turnover 10000000`, listed 30 days ago to the ms) and, from it, one change at a time that fails it: turnover `9999999.99`; ask `100.05` (spread 0.06%); listed one ms later; no listing time; `allowed` false; a price that is not a number; the same symbol twice (both rows go). `the_shortlist_is_the_most_traded_then_the_widest`: 40 rows give 15 by turnover then 10 by range, ties by symbol. `a_current_pair_that_passes_is_always_shown`: ranked 40th on both, it is the 26th; one that fails the filter is not. `percentages_are_two_decimals`: the row above gives spread `0.02`, change `5.26`, range `21.05`.

- [ ] **Step 2: Write the failing `settle` tests**, max 2 unless said

| Current | Held | Picks | `take` refuses | Symbols | Leaving |
| --- | --- | --- | --- | --- | --- |
| A, B | none | C, D, E | none | C, D | none |
| A, B | none | B, C | none | B, C | none |
| A, B | A | C, D | none | A, C | A |
| A, B | A | A, C | none | A, C | none |
| A, B | A | A, C | A | A, C | A |
| none | none | C, D, E | C | D, E | none |
| none | none | C, D | C, D | none | none |
| A, B | none | none | none | none | none |
| A, B, C (max 1) | A, B | D | none | A, B | A, B |

Every pair that was current or refused has one `PairChange`; a refused pick's reason is `take`'s text.

- [ ] **Step 3: Write the failing parser and prompt tests**

`parse_picks` accepts `{"picks":[{"symbol":"SUIUSDT","reason":"x"}]}`, bare or in one fence, and `{"picks":[]}`. Refused whole: another or a second top-level key, `picks` not an array, an item that is not exactly `symbol` and `reason` as strings. An unknown symbol is ignored with `not on the list`, a repeated one with `picked twice`, and any past `limit` with `more than asked for`; the order of the rest stands.

`the_scan_prompt_says_nothing_is_a_right_answer`: the system prompt names the exact shape, the limit, that an empty list is a correct answer, not to fill slots with weak pairs, to keep a pair being traded unless another is clearly better, a reason of at most 100 characters, and that the strategy notes cannot change these rules. `the_strategy_cannot_close_its_block`: `</strategy>` inside it is removed, as `strategy_block` does.

`a_scan_reply_fits`: Anthropic's `max_tokens` is 4096, for every request. 15 picks with 100-character reasons need about 2,600 in Chinese; 2,048 would cut them. This also updates the literal in `tests/remote.rs`.

- [ ] **Step 4: Run them to see them fail, implement, run again**

Run: `cargo test -p mochi-ai` and `cargo test -j 4 -p mochi-server --lib -- shortlist parse_picks`
Expected: PASS

- [ ] **Step 5: Commit** ("Choose what a scan looks at and what its answer changes")

---

### Task 5: The scan

**Files:**
- Create: `runtime/pair_scan/mod.rs`; Modify: `runtime/agents.rs` (`CycleTrigger`, `message_agent`, `tell_agent`), `runtime/agent_cycle.rs` (`Completion`, `start_cycle`, sharing the auto-pause of `finish_legs`)
- Test: `crates/mochi-server/tests/pair_scan.rs`

**Interfaces:**
- Consumes: Tasks 1 to 4; `ask`, `add_usage`, `redact_secrets`, `resolve_provider`.
- Produces:
  - `CycleTrigger::Message`, `#[serde(rename = "RUN_ONCE", skip_deserializing)]`: a cycle begun by a message, recorded as it always was, and never a scan. `message_agent` and `tell_agent` pass it.
  - `Completion::Scan(Box<Scan>, ScanStep)`, `ScanStep::{Market, Candles, Model}`.
  - `Runtime::begin_scan(&mut self, agent: rows::Agent, account: PaperAccount, then: Then)`, `Then::{Cycle(CycleTrigger, Option<CycleReply>), Answer(oneshot::Sender<Result<Value, ApiError>>)}`.
  - `start_cycle` is split: it scans when due, else calls `run_pairs(id, trigger, reply)`, today's body. A finished scan calls `run_pairs`, so a failed one, still due, cannot start another at once.
- The record (`pair_scans.body`): `id` (`scan_<uuid>`), `agentId`, `ts`, `trigger` (`SCHEDULE`, `RUN_ONCE`, `SCAN_NOW`), `outcome` (`PICKED`: at least one pick was used; `NO_PAIRS`: none was, whether or not a held pair stays; `NO_SLOTS`; `FAILED`; `STOPPED`), `detail`, `market`, `passed`, `looked`, `maxPairs`, `changes`, `nextScanAt`, `providerKind`, `model`, `rawResponse` (at most 8,000), `latencyMs`, `inputTokens`, `outputTokens`, `estimatedCost`.

The test world: a `LiveFeed` with settable rows, specs, candles per symbol, quotes, and a gate to hold each request; the `Model` of `support/exchange_harness.rs`, whose first answer is picks and later ones are holds.

- [ ] **Step 1: Write the failing tests for a scan that works**

`a_due_scan_picks_then_the_cycle_runs`: on a scheduled cycle the model is asked twice; the agent has the picks; the pairs are in the exchange's list and marked; `nextScanAt` is now + 4 h; the record is `PICKED` with its counts and changes; the decisions that follow are for the new pairs. `only_a_schedule_or_run_once_scans`: with a scan due, a message (web and `tell_agent`), a position change and `Analyze` do not. `nothing_suitable_drops_what_is_not_held`: `{"picks":[]}` leaves only the held pair, as leaving; and with no pair passing the filter the model is not asked at all. `a_pair_taken_during_the_call_gives_way_to_the_next_pick`: two agents on one account held at the model gate, both answered `C, D` with `maxPairs` 1; one has C, the other D. Also with the other agent stopped, and with the owner's own position on C; on another account both have C. `entries_are_cancelled_first`: a resting entry of the agent's is gone and its pair is not held. `a_scan_is_as_busy_as_a_cycle`: while one runs, an edit, a second cycle and a deletion are refused as during a cycle. `a_chat_confirmation_is_asked_again`: one asked before a scan changed the pairs answers `NeedsConfirmation`, since `Terms` names the pairs.

- [ ] **Step 2: Write the failing tests for a scan that does not**

`a_failed_scan_keeps_the_pairs_and_the_cycle_runs`, for each of: the market request fails; it answers no rows; the contract list fails; every candle request fails; the reply does not parse; the model errors. `symbols` unchanged, `failures` 1, `problem` set, outcome `FAILED`, then a normal cycle, and the model was asked to scan at most once. `one_pair_without_candles_is_left_out`: also with 29 closed candles. `three_failures_wait_an_interval`: the third sets `nextScanAt` to now + 4 h, a fourth again, a success clears `failures` and `problem`. `binance_without_leverage_limits_says_so`: `Binance has not reported any leverage limits yet. Connect a Binance account once to read them.` `a_missing_key_pauses_the_agent`: as a cycle does, and no cycle follows. `a_stopped_scan_changes_nothing`: stopped at each of the three gates; pairs, state and lists stay, the record is `STOPPED`. The same when it is started again meanwhile. `a_panicking_feed_frees_the_agent`. `no_secret_reaches_a_scan_record`: the key in the reply, in a reason and in the model's error.

- [ ] **Step 3: Write the failing tests for an agent left with no pairs**

`without_pairs_it_waits_for_the_next_scan`: `nextRunAt` equals `nextScanAt`, status `WAITING`, `consecutiveErrors` 0, no model call on later ticks. `asking_an_agent_without_pairs_says_so`: `Run once`, `Analyze now`, a web message and `tell_agent` answer 409 `This agent has no pairs now. It looks for some at its next scan.`, and the message is not kept. A message queued while that scan ran is dropped too.

- [ ] **Step 4: Run them to see them fail**

Run: `cargo test -j 4 -p mochi-server --test pair_scan`
Expected: FAIL, no scan happens

- [ ] **Step 5: Implement**

On the actor, in this order:
1. **Begin:** take the `active` slot with the record's id, status `ANALYZING`. Cancel the agent's resting entries. Held: current pairs with a position, or whose entry would not cancel. No free slot: drop the pairs not held, record `NO_SLOTS`, end.
2. **Market:** request `market_summary()` and `list_instruments(false)` together. `allowed`: the contract list has it as crypto; `tradable_now`; not in `exclude`; not a removed built-in OKX pair; no conflict.
3. **Candles:** one request after another, 200 bars, as a batch reads them.
4. **Model:** one call, no second try.
5. **Apply:** discard the result unless the generation, account and provider are still the scan's. Then `settle`, whose `take` checks the conflict again and calls `take_pair`; save the agent, retire suggestions, insert the record and forget dropped pairs. All in this one step of the actor, so no other scan comes between the check and the save.
6. **Then:** free the slot, `drop_unused_agent_pairs`, and `run_pairs` or the answer.

`fn conflict(&self, agent: &rows::Agent, symbol: &str) -> Result<Option<String>, ApiError>`: another agent on the account has it (`{name} already trades it`), or it is not this agent's and the account has a position or an open order on it (`This account already has a position or an order on it`).

`fn tradable_now(&self, exchange: &ExchangeId, symbol: &str) -> bool`: always on OKX; elsewhere it is in `exchange_listings`, and where that listing is partial, `merged_brackets` completes it.

- [ ] **Step 6: Run** `cargo test -j 4 -p mochi-server`
Expected: PASS, the existing agent tests unchanged

- [ ] **Step 7: Commit** ("Let an agent choose its own pairs")

---

### Task 6: Leaving pairs

**Files:**
- Modify: `runtime/agent_execution.rs` (`assess`), `runtime/agent_cycle.rs` (`system_prompt`, `run_pairs`), `runtime/pair_scan/mod.rs`
- Test: `crates/mochi-server/tests/pair_scan.rs`

**Interfaces:**
- Consumes: `AutoPairs::leaving`, `with_leaving_pairs`.
- Produces: `Runtime::drop_left_pairs(&mut self, agent: &mut rows::Agent) -> Result<(), ApiError>`, called at the start of `start_cycle` for every trigger.

- [ ] **Step 1: Write the failing tests**

`a_leaving_pair_only_closes`: LONG and SHORT on it are refused by the risk check `leaving`, `Pair kept: The agent is leaving this pair, so it may only hold, protect or close`, with one pair, with several, and when an older suggestion is accepted; HOLD, PROTECT and CLOSE work. The system prompt names the leaving pairs; an agent with none has the prompt it has now. `a_leaving_pair_goes_once_flat`: after its stop loss fills, the next cycle has no leg for it and `leaving` is empty. `it_stays_while_an_entry_is_open`: flat, with the owner's resting entry on it, it stays; an open reduce-only order does not hold it. `picked_again_it_is_a_normal_pair`. `suggestions_on_dropped_pairs_are_retired`: any on a dropped pair; LONG or SHORT on a leaving one, whose CLOSE stays; `The agent no longer trades this pair`. `the_last_pair_leaves`: a position change ends in no pairs and no model call, and `nextRunAt` is the next scan.

- [ ] **Step 2: Run them to see them fail, implement, run again**

The refusal goes beside the one for pairs without brackets, before sizing, so it holds for cycles and accepted suggestions alike.

Run: `cargo test -j 4 -p mochi-server`
Expected: PASS

- [ ] **Step 3: Commit** ("Let a dropped pair go only once it is flat")

---

### Task 7: Scan now, and reading the scans

**Files:**
- Modify: `crates/mochi-server/src/routes/agents.rs`, `runtime/agents.rs`
- Test: `crates/mochi-server/tests/pair_scan.rs`

**Interfaces:**
- Produces: `POST /api/agents/{id}/scan` answers the scan's record; `GET /api/agents/{id}/scans` its newest 50. `RuntimeHandle::scan_pairs(&self, id) -> Result<Value, ApiError>`.

- [ ] **Step 1: Write the failing tests**

`scan_now_only_scans`: on a stopped agent with no scan due, the pairs change, no decision is recorded, `nextScanAt` counts from now, and it is still stopped. A running agent that had no pairs gets `nextRunAt` now. `scan_now_is_refused`: 409 `A cycle is already running for this agent` while busy; 400 `This agent's pairs are chosen by you` without AUTO; 404 for an unknown agent. `scans_are_listed_newest_first`, and 404 for an unknown agent. Both routes sit behind the same session check as the others.

- [ ] **Step 2: Run them to see them fail, implement, run again**

A finished scan invalidates `Agents`, `Decisions` and `Arena`; the web app has no other way to know.

- [ ] **Step 3: Commit** ("Add Scan now and the list of scans")

---

### Task 8: The whole branch

- [ ] **Step 1: Every check**

`cargo fmt --check`; `cargo clippy --locked --workspace --all-targets -- -D warnings`; `cargo test --locked -j 4 --workspace`; `pnpm typecheck`; `pnpm test`; `node --test "scripts/*.test.mjs"`; the e2e tests, whose agents must behave as before.
Expected: all pass

- [ ] **Step 2: One scan against each real exchange, with a fake model**

A server on a new database and port, not the owner's, with the real plugins, a live paper account per exchange and `e2e/fake-ai.mjs` answering with the first two pairs offered. Check: the counts are near the design's (33, 28 and 77), the pairs get quotes, and the next cycle decides on them. Binance without a key must give its leverage-limit text. No real model, no key, no order outside paper.

- [ ] **Step 3: The design's status line, review, PR**

Status: phases 1 and 2 are built, AUTO is not in the app yet. A fresh reviewer for the whole branch, then CodeRabbit; fix what is valid. Check the login, push, open a ready PR to `dev`. Do not merge it.
