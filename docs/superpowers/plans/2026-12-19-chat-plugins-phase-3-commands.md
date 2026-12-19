# Chat plugins, phase 3: the command table — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A whitelisted user can read status, run the allowed commands and message an agent through an integration plugin, with every check made by the core.

**Architecture:** The plugin relays two new events, `command` and `press` (a button), and the core replies with one new request, `respond`. The keeper hands each event to a new `runtime/integrations/commands/` module, which checks who asks, parses the text, runs what the matching HTTP route runs, and returns one answer. Commands that move positions or add risk answer with a prompt whose button carries a single-use code; the core resolves the action again when it is pressed.

**Tech Stack:** Rust (tokio, serde, schemars, `png` for charts), React + vitest.

**Spec:** `docs/superpowers/specs/2026-12-17-chat-integration-plugins-design.md`

**Phases:** 2 protocol and host (merged, PR 67), 3 command table (this plan), 4 Discord plugin, 5 Telegram plugin. No real bot exists until phase 4: this phase is proved with test plugins.

## Deviations from the spec, on purpose

1. **One `press` event replaces `confirm`.** A button carries a value the core chose (`execute:<id>`, `dismiss:<id>`, `confirm:<code>`, `cancel:<code>`, at most 64 bytes, which fits Telegram's `callback_data` and Discord's `custom_id`). Confirming is pressing one of them.
2. **No `features` in the manifest.** Both planned platforms have buttons and images. A platform without buttons can ask its user to type the value back, with nothing to declare.
3. **A command's arguments are one string,** the text after its name. The core knows the agents, accounts and pairs, so only it can split `tell My Agent be careful` correctly.
4. **`tell` never waits in a queue.** If the agent is busy the answer says so, and a message its own cycle did not read is withdrawn. The spec's rule for queued messages (drop them when the mode changes) is then not needed, and a message can never reach a later cycle that may trade.
5. **A command older than 2 minutes is refused, and one interaction runs once.** Platforms hand over missed messages after an outage; a `tell` from hours ago must not run. Not in the spec.
6. **A refused stranger still gets an answer on the wire,** `denied`, with no text. The plugin then stays silent (Telegram) or shows "not available" (Discord), as the spec says.
7. **A plugin that stops answering is restarted.** After 3 timeouts in a row of `deliver` or `respond` the keeper stops it, which counts toward the existing restart limit (5 in 10 minutes, then stopped until **Retry**). This settles what phase 2 left open.
8. **`close` takes an optional side.** OKX hedge mode can hold a long and a short on one pair; without a side such a command is refused with the choices.

## Commands

| command | scope | runs |
| --- | --- | --- |
| `status`, `positions [account]`, `agents`, `agent <agent>`, `signals`, `chart <symbol> [timeframe] [account]` | `read` | at once |
| `pause <agent>`, `stop_all`, `disarm <account>`, `dismiss <signal>` | `act` | at once |
| `start <agent>`, `resume <agent>`, `close <account> <symbol> [long\|short]`, `execute <signal>` | `act_confirmed` | after Confirm |
| `tell <agent> <text>` | `instruct` | at once; after Confirm for an AUTO agent on an armed exchange account |
| `mode <agent> signal` | `settings` | at once |
| `mode <agent> auto` | `settings` | after Confirm |

Never in the table: arming, the master password, unlocking, keys, limits, plugins, creating or editing agents.

## Global Constraints

- Only the core decides: whitelist, chat, scope, age, rate, parsing and confirmation are checked in the core for every `command` and every `press`, whatever the plugin checked.
- Each command runs what its HTTP route runs, checks included. No new path to an order: `close` uses `ExecutionEngine::close_position`, `execute` uses `assert_can_execute_signal` then `execute_signal`, `tell` goes through the agent cycle.
- Nothing is ever resent after an unknown outcome: not an order, and not an answer. An action that started finishes and is logged even if the plugin dies meanwhile.
- A plugin is never sent an exchange key, an AI key or the session token. Every answer text passes `Runtime::redact`; every text from the plugin is masked, stripped of control characters and truncated before it is logged or shown.
- Scopes are read from the owner's record, never from the manifest. The plugin's manifest version stays `INTEGRATION_PROTOCOL_VERSION` 1: no official plugin has shipped.
- Limits: interaction id 1 to 128 printable ASCII characters; command name 32; arguments 4000 characters; button value 64 bytes; button label 64 characters; 8 buttons per card; 20 listed rows, then "and N more". A field over its limit drops the event.
- 20 commands and presses a minute per user per plugin; then one "slow down" answer, then silence until the minute ends. At most 8 commands at once per plugin; more are answered "busy".
- A confirmation code is bound to plugin, user and chat, lasts 60 seconds, works once, and is forgotten when the plugin stops.
- `tell` waits at most 5 minutes for the agent's cycle, then answers that it is still running. The text is logged as its length only.
- Answers use the owner's saved `Wording` (en, zh-Hant, zh-Hans, ja). Command names, API values and errors from the backend stay English.
- Interface text goes through `t`/`msg`, with entries in `zh-Hant`, `zh-Hans` and `ja`.
- Money in answers uses `Dec`, never `f64`. Chart pixels may use `f64`.
- Exchange plugins, their protocol, `docs/plugin-protocol.schema.json` and the existing HTTP answers stay unchanged.
- Before the PR: CodeRabbit CLI against `dev`, fix valid findings; the GitHub login is `rinnyanneko`; PR targets `dev`; do not merge.
- Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. The position grows, shrinks or flips between the prompt and Confirm: nothing is closed and the answer says it changed → Task 7, `a_close_that_changed_is_refused`.
2. Someone is removed from the whitelist, or the plugin loses its scope, while their prompt is open: Confirm does nothing → Task 7, `confirm_checks_the_user_again`.
3. The platform hands over an old or repeated command after an outage: it does not run → Task 3, `an_old_command_is_refused`, `an_interaction_runs_once`.
4. The account is armed between a `tell` being sent and its cycle starting: the message does not reach an agent that may trade without a confirmation → Task 8, `arming_meanwhile_asks_for_confirmation`.
5. A command is slow (a model call, an exchange order): notifications and other commands still go through → Task 2, `a_slow_command_delays_nothing_else`.

---

### Task 1: The protocol and the plugin side

**Files:**
- Modify: `crates/mochi-plugin-protocol/src/integration.rs`, `tests/integration_wire.rs`, `docs/integration-protocol.schema.json` (generated), `crates/mochi-plugin-sdk/src/integration.rs`, `examples/log-integration.rs`, and the matches on these enums in `crates/mochi-server`

**Interfaces:**
- Produces in `integration.rs`:

```rust
pub enum Scope { Notify, Read, Act, ActConfirmed, Instruct, Settings }   // snake_case
pub struct Button { pub label: String, pub value: String }
// Card gains: #[serde(default, skip_serializing_if = "Vec::is_empty")] pub buttons: Vec<Button>

/// Who did something on the platform, and when. Flattened into both events.
pub struct Origin {
    pub interaction: String,   // the plugin's id for it; `respond` names it
    pub user: String, pub chat: String, pub private: bool,
    pub sent_at_ms: i64,       // the platform's time, not when the plugin read it
}
IntegrationEvent::Command { #[serde(flatten)] origin: Origin, name: String, args: String }
IntegrationEvent::Press   { #[serde(flatten)] origin: Origin, value: String }

IntegrationRequest::Respond { interaction: String, answer: Answer }
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Answer {
    Card { card: Card, image: Option<String> },   // image: a PNG, base64
    /// Not someone the owner allows. Say nothing about why.
    Denied,
}
```

`Debug` of a command prints the length of `args`, not the text.

- In the SDK, `StatusSender` becomes `EventSender` with `status(state, reason)`, `command(origin, name, args)` and `press(origin, value)`. `Integration` gains:

```rust
fn respond(&self, interaction: String, answer: Answer) -> impl Future<Output = Result<(), IntegrationError>> + Send;
```

- [ ] **Step 1: Write the failing tests**

```rust
// integration_wire.rs
#[test] fn a_command_is_an_event() {}            // the exact JSON line decodes to Command and back
#[test] fn a_press_is_an_event() {}
#[test] fn respond_round_trips() {}              // Card with image and buttons, and Denied
#[test] fn a_card_without_buttons_is_unchanged() {} // no "buttons" key: a phase 2 card encodes as before
#[test] fn a_command_debug_hides_its_text() {}   // "hunter2" not in format!("{event:?}"), its length is
// sdk integration.rs
#[tokio::test] async fn events_are_written_as_lines() {}
#[tokio::test] async fn respond_reaches_the_integration() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-plugin-protocol -p mochi-plugin-sdk --all-features`. Expected: does not compile.
- [ ] **Step 3:** Implement. `scope_names` in `runtime/integrations/mod.rs` names every scope through serde, so a new one cannot be forgotten. Until Task 2 the keeper ignores the two events. Regenerate the schema with `MOCHI_UPDATE_SCHEMA=1`.
- [ ] **Step 4:** Run the same command, `cargo check --workspace --exclude mochi-launcher --all-targets`, and `git diff --exit-code docs/plugin-protocol.schema.json`. Expected: pass, no diff.
- [ ] **Step 5:** Commit: `Let an integration plugin relay commands and button presses`.

---

### Task 2: The keeper carries commands and answers

**Files:**
- Modify: `crates/mochi-server/src/runtime/integrations/keeper.rs`, `mod.rs`
- Create: `crates/mochi-server/src/runtime/integrations/commands/mod.rs`
- Test: `crates/mochi-server/tests/integrations.rs` (the `Fake` plugin records `respond` and can send a command or a press)

**Interfaces:**
- Produces in `commands/mod.rs`:

```rust
pub(super) enum Ask { Command { name: String, args: String }, Press { value: String } }
/// Checks and runs one thing asked through plugin `id`. `None`: say nothing at all.
pub(super) async fn answer(runtime: RuntimeHandle, id: String, origin: Origin, ask: Ask) -> Option<Answer>;
```

In this task `answer` returns `Denied` for everything; Task 3 fills it in.

Each event runs in its own spawned task, so an action finishes even when the keeper stops. The keeper holds the results in a `FuturesUnordered` and sends each `respond` at once, next to a running `deliver`. An answer belongs to the process that asked: when the link stops, it is dropped, never sent to the next one. An event that breaks a limit is dropped and logged without its content.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn a_command_is_answered() {}                     // respond names the same interaction
#[tokio::test] async fn a_slow_command_delays_nothing_else() {}        // a hung deliver, then a command: answered; and the reverse
#[tokio::test] async fn more_than_eight_at_once_are_told_to_wait() {}
#[tokio::test] async fn an_answer_is_not_sent_to_the_next_process() {} // crash while answering: no respond after the restart
#[tokio::test] async fn a_plugin_that_stops_answering_is_restarted() {} // 3 timed-out deliveries: configured again
#[tokio::test] async fn an_event_over_a_limit_is_dropped() {}
```

The timeout test needs a short `CALL_TIMEOUT`: pass it through `RuntimeOptions` behind `test-seams`, next to `integration_restarts`.

- [ ] **Step 2:** Run `cargo test -p mochi-server --test integrations`. Expected: the new tests FAIL.
- [ ] **Step 3:** Implement. One answered call resets the timeout count; `Refused` and other errors are answers.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Answer what an integration plugin relays`.

---

### Task 3: Who may ask

**Files:**
- Create: `crates/mochi-server/src/runtime/integrations/commands/gate.rs`
- Modify: `commands/mod.rs`, `runtime/integrations/mod.rs` (the gate's state lives in `Integrations`, per plugin, and is cleared by `stop`)

**Interfaces:**

```rust
pub(super) struct Gate { /* recent interactions, per-user counts, strangers since the last log line */ }
pub(super) enum Entry { Run, Denied, TooOld, SlowDown, Silent }
impl Gate {
    pub(super) fn enter(&mut self, access: &IntegrationAccess, origin: &Origin, now_ms: i64, at: Instant) -> Entry;
}
impl Runtime {
    /// One operation log line: plugin, user, chat, what was asked, how it ended.
    fn log_command(&self, id: &str, origin: &Origin, asked: &str, outcome: &str);
}
```

Order: repeated interaction → `Silent`; user not listed, or a chat that is neither private nor listed → `Denied`; older than 2 minutes → `TooOld`; rate → `SlowDown` once, then `Silent`. The last 1000 interactions per plugin are remembered. A disabled plugin or one without the command's scope is refused after the gate, by name of the missing permission.

Strangers are not logged one by one: at most one line a minute per plugin, `N commands from people not on the list`.

- [ ] **Step 1: Write the failing tests** (unit tests on `Gate`; the last two in `tests/integrations.rs`)

```rust
#[test] fn a_listed_user_in_private_is_let_in() {}
#[test] fn a_listed_user_in_an_unlisted_group_is_denied() {}
#[test] fn a_stranger_in_a_listed_group_is_denied() {}
#[test] fn an_old_command_is_refused() {}            // 120_001 ms; one from the future runs (a slow PC clock)
#[test] fn an_interaction_runs_once() {}
#[test] fn the_21st_in_a_minute_is_told_once() {}    // then Silent, and Run again after the minute
#[tokio::test] async fn a_command_outside_the_granted_scopes_is_refused() {} // scopes ["notify"], "status"
#[tokio::test] async fn strangers_are_logged_once_a_minute_without_text() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-server gate` and `--test integrations`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the same. Expected: pass.
- [ ] **Step 5:** Commit: `Check who sent a chat command`.

---

### Task 4: Reading a command

**Files:**
- Create: `commands/parse.rs`, `commands/words.rs`
- Modify: `commands/mod.rs`, `runtime/notify_message.rs` (give `Message` a constructor for answers and `buttons`)

**Interfaces:**

```rust
pub(super) struct Known { accounts: Vec<Named>, agents: Vec<Named>, signals: Vec<Named>, symbols: Vec<String> }
pub(super) struct Named { id: String, name: String }
pub(super) enum Command {
    Status, Positions { account: Option<String> }, Agents, Agent { agent: String }, Signals,
    Chart { symbol: String, timeframe: Option<Timeframe>, account: Option<String> },
    Pause { agent: String }, StopAll, Disarm { account: String }, Dismiss { signal: String },
    Start { agent: String }, Resume { agent: String },
    Close { account: String, symbol: String, side: Option<PositionSide> }, Execute { signal: String },
    Tell { agent: String, text: String }, Mode { agent: String, auto: bool },
}                                                        // ids, never names
impl Command { pub(super) fn scope(&self) -> Scope; }
pub(super) enum Misread { Unknown, Missing(&'static str), NotFound { what: &'static str, text: String }, Ambiguous { what: &'static str, choices: Vec<String> } }
pub(super) fn parse(name: &str, args: &str, known: &Known) -> Result<Command, Misread>;
```

Rules: names match case-insensitively, whole names only; an id matches whole or, for signals, by a prefix of at least 6 characters. `tell` takes the longest agent name that starts the text and is followed by whitespace, and keeps the rest as typed, newlines included. `close` and `mode` read their last words first; `chart` reads the symbol, then a timeframe if the next word is one, then the account. `BTC` finds `BTCUSDT` when no pair is called `BTC`.

`words.rs` holds the answers' fixed texts in the four languages and turns a `Misread` into a card. `Unknown` lists the commands this plugin's scopes allow.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn every_command_in_the_table_parses() {}        // one line per row, names in mixed case
#[test] fn names_with_spaces_are_found() {}              // "close Main OKX BTCUSDT long"
#[test] fn the_longest_agent_name_wins() {}              // agents "Bot", "Bot 2": "tell Bot 2 hi"
#[test] fn a_tell_keeps_its_lines() {}
#[test] fn two_agents_with_one_name_are_refused_with_choices() {}  // each choice shows its account
#[test] fn a_short_signal_id_must_be_unique() {}
#[test] fn nothing_outside_the_table_parses() {}         // arm, unlock, connect, limits, "execute; arm"
#[test] fn every_word_exists_in_every_language() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-server commands::`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the same. Expected: pass.
- [ ] **Step 5:** Commit: `Parse chat commands against what exists`.

---

### Task 5: Read commands

**Files:**
- Create: `commands/read.rs`, `runtime/arena.rs` (`ArenaRow` and `arena_rows` moved unchanged from `routes/later.rs`, so the core need not call a route)
- Modify: `routes/later.rs`, `commands/mod.rs`

**Interfaces:**
- `pub(super) async fn read(runtime: &RuntimeHandle, command: Command, wording: &Wording) -> Result<Message, ApiError>`
- `status`: per account its name, Paper/Demo/Live, equity, today's PnL (`daily_risk`, since 00:00 UTC), open PnL, armed or not, or "not connected".
- `positions`: side, size, entry, mark, PnL, stop and target per position.
- `agents`: name, pairs, mode, running or why not. `agent`: the arena row's result, win rate and trade count, and its last 3 decisions with their outcome.
- `signals`: pending suggestions with their 8-character id, agent, action, pair and expiry. Live ones only, as for notifications.

- [ ] **Step 1: Write the failing tests** in `tests/integrations.rs`

```rust
#[tokio::test] async fn status_shows_each_account() {}                 // paper figures equal GET /api/accounts/{id}
#[tokio::test] async fn a_disconnected_exchange_account_says_so() {}   // and the others are still shown
#[tokio::test] async fn positions_can_be_limited_to_one_account() {}
#[tokio::test] async fn an_agents_card_matches_the_arena() {}          // figures equal GET /api/arena
#[tokio::test] async fn a_long_list_is_cut_with_a_count() {}           // 25 accounts: 20 and "and 5 more"
#[tokio::test] async fn answers_use_the_saved_language_and_terms() {}
#[tokio::test] async fn a_key_in_an_agents_name_is_redacted() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-server --test integrations`. Expected: the new tests FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-server`. Expected: pass, arena tests unchanged.
- [ ] **Step 5:** Commit: `Answer read commands from chat`.

---

### Task 6: Commands that lower risk

**Files:**
- Create: `commands/act.rs`
- Modify: `routes/agents.rs`, `routes/exchange.rs`, `runtime/agents.rs`, `runtime/exchange.rs`, `runtime/ai_api.rs`, `commands/mod.rs`

**Interfaces:**
- Moved out of the routes, so both callers share one sequence:

```rust
impl Runtime {
    /// Disarms every live account, stops the agents, then the replay, whatever fails.
    pub fn stop_everything(&mut self) -> Result<usize, ApiError>;
    pub fn disarm_account(&mut self, id: &str) -> Result<(), ApiError>;
    /// The mode alone, under the same checks as an edit: refused while a cycle runs.
    pub fn set_agent_mode(&mut self, id: &str, auto: bool) -> Result<rows::Agent, ApiError>;
}
pub(super) async fn act(runtime: &RuntimeHandle, command: Command) -> Result<Message, ApiError>;
```

- Serves `pause`, `stop_all`, `disarm`, `dismiss` and `mode <agent> signal`. `pause` gives the detail "Paused from chat".

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn stop_all_does_what_the_button_does() {}   // disarmed, agents idle, replay stopped
#[tokio::test] async fn disarm_pauses_auto_agents() {}            // the route's result, on the fake OKX
#[tokio::test] async fn pause_and_dismiss_run_at_once() {}
#[tokio::test] async fn signal_mode_is_immediate() {}
#[tokio::test] async fn a_busy_agents_mode_is_not_changed() {}
#[tokio::test] async fn each_action_is_logged_with_its_outcome() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-server --test integrations`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-server`. Expected: pass, route tests unchanged.
- [ ] **Step 5:** Commit: `Let chat pause, stop, disarm and dismiss`.

---

### Task 7: Confirmed commands

**Files:**
- Create: `commands/confirm.rs`
- Modify: `commands/act.rs`, `commands/mod.rs`, `runtime/integrations/mod.rs` (open prompts, cleared by `stop`)

**Interfaces:**

```rust
/// What a confirmed command will do, resolved now. Equal means nothing the owner was shown changed.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Plan {
    Run { agent: String, account: String, auto: bool, armed: bool, resume: bool },
    Close { account: String, symbol: String, position: String, side: PositionSide, quantity: String },
    Execute { signal: String, decision: Value },
    Auto { agent: String, account: String, armed: bool },
    Tell { agent: String, account: String, text: String },
}
impl Runtime { pub(super) fn plan(&self, command: &Command) -> Result<Plan, ApiError>; }

pub(super) struct Prompts { /* code -> (user, chat, command, plan, expires) */ }
impl Prompts {
    pub(super) fn open(&mut self, origin: &Origin, command: Command, plan: Plan, at: Instant) -> String; // 128 random bits
    /// Takes the prompt away whatever the caller does next. `None`: unknown, used, expired or someone else's.
    pub(super) fn take(&mut self, origin: &Origin, code: &str, at: Instant) -> Option<(Command, Plan)>;
}
```

The prompt card names agent, account (and Paper, Demo or Live), pair, side and size, and has Confirm and Cancel. A press by someone else does not use the prompt up. On Confirm the gate, the scope and `plan` run again; a different `Plan` is refused with "This changed since you were asked. Send the command again." Then the same calls as the routes: `start_agent`/`resume_agent`, `close_position` (fraction 1, client order id `manual:<uuid>`, the position's id), `assert_can_execute_signal` and `execute_signal`, `set_agent_mode`. A rejected order is reported as rejected with its reason.

- [ ] **Step 1: Write the failing tests** (`Prompts` as unit tests, the rest in `tests/integrations.rs`)

```rust
#[test] fn a_code_works_once() {}
#[test] fn a_code_expires_after_60_seconds() {}
#[test] fn someone_elses_press_leaves_the_prompt() {}    // other user, other chat
#[tokio::test] async fn close_asks_then_closes() {}      // nothing traded before Confirm
#[tokio::test] async fn a_close_that_changed_is_refused() {}   // grew, shrank, flipped, gone
#[tokio::test] async fn a_hedged_pair_needs_a_side() {}
#[tokio::test] async fn confirm_checks_the_user_again() {}     // removed from the list, or scope gone
#[tokio::test] async fn execute_runs_the_risk_engine() {}      // a refusal is shown, as on the page
#[tokio::test] async fn execute_on_a_disarmed_account_keeps_the_suggestion() {}
#[tokio::test] async fn start_on_a_disarmed_account_is_refused_before_asking() {}
#[tokio::test] async fn cancel_does_nothing() {}
#[tokio::test] async fn a_replaced_plugin_cannot_use_an_old_code() {}
#[tokio::test] async fn an_order_finishes_when_the_plugin_dies() {}  // one order, logged, not repeated
```

- [ ] **Step 2:** Run `cargo test -p mochi-server confirm` and `--test integrations`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the same. Expected: pass.
- [ ] **Step 5:** Commit: `Ask before a chat command moves a position`.

---

### Task 8: Messages to an agent

**Files:**
- Create: `commands/tell.rs`
- Modify: `runtime/agents.rs`, `runtime/agent_cycle.rs`, `commands/mod.rs`

**Interfaces:**

```rust
impl RuntimeHandle {
    /// Runs one cycle with `text` in its prompt, and no other cycle ever sees it. `confirmed`
    /// says the owner agreed that it may trade at once. Refused while the agent is busy.
    pub(super) async fn tell_agent(&self, id: String, text: String, confirmed: bool) -> Result<Told, ApiError>;
}
pub(super) enum Told { NeedsConfirmation, Read(Vec<Value>), NotRead(String) }   // the decisions, or why
```

- The check (AUTO and `is_armed`), the message and `begin_cycle` happen in one actor call, so nothing changes between them.
- A waiting message gains the cycle it belongs to: `Agents::take_messages(agent, cycle)` gives a tied one only to that cycle (the token in `agents.active`); messages from the web page stay untied and work as before.
- A model cycle that ends before asking (no quote, unsynced) answers `NotRead` with the reason, and the message is gone.
- The answer card shows each decision: pair, action, reasoning (cut to the note limit) and outcome.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn a_paper_agent_is_told_at_once() {}       // the fake model saw the text; the card has its answer
#[tokio::test] async fn an_armed_auto_agent_needs_confirmation() {}
#[tokio::test] async fn arming_meanwhile_asks_for_confirmation() {}
#[tokio::test] async fn a_busy_agent_refuses_and_keeps_nothing() {}   // its next cycle has no ownerMessage
#[tokio::test] async fn a_message_its_cycle_did_not_read_is_gone() {}
#[tokio::test] async fn a_web_message_still_waits_for_the_next_cycle() {}
#[tokio::test] async fn a_tell_is_logged_as_its_length() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-server`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the same. Expected: pass, with the existing message tests unchanged.
- [ ] **Step 5:** Commit: `Send an agent a message from chat`.

---

### Task 9: Charts

**Files:**
- Create: `crates/mochi-server/src/runtime/chart_image.rs`
- Modify: `crates/mochi-server/Cargo.toml` (`png`, already in `Cargo.lock`), `routes/market.rs` (the candle lookup moves to a `RuntimeHandle` method both use), `commands/read.rs`

**Interfaces:**

```rust
pub struct Mark { pub ts: i64, pub price: f64, pub buy: bool }
/// 900 x 500: candles, price and time labels, and the fills as triangles. Deterministic.
pub fn chart_png(candles: &[Candle], marks: &[Mark], rise: [u8; 3], fall: [u8; 3]) -> Option<Vec<u8>>;  // None: no candles
impl RuntimeHandle {
    pub async fn market_candles(&self, exchange: Option<ExchangeId>, source: DataSource, symbol: &str, timeframe: Timeframe, limit: usize) -> Result<Vec<Candle>, ApiError>;
}
```

Drawn as rectangles into an RGB buffer, with a small built-in 5x7 bitmap of the digits and `.:-`: no font file and no drawing library. Times are UTC, and the card says so. Colours are the owner's.

120 candles; timeframe `1h` unless given. With an account, its exchange, source and that account's fills on the pair. Without one, the live market of the accounts' exchanges that lists the pair, and no marks; if several exchanges list it, the answer asks for an account.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn a_chart_is_a_900_by_500_png() {}              // decoded with `png`
#[test] fn rising_and_falling_candles_use_the_owners_colours() {}
#[test] fn flat_or_single_candles_do_not_divide_by_zero() {}
#[test] fn marks_outside_the_candles_are_left_out() {}
#[tokio::test] async fn chart_answers_with_an_image() {} // respond carries base64 that decodes
#[tokio::test] async fn a_pair_on_two_exchanges_asks_for_an_account() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-server chart`. Expected: does not compile.
- [ ] **Step 3:** Implement. Render in `spawn_blocking`. Write one sample to the scratchpad and look at it.
- [ ] **Step 4:** Run `cargo test -p mochi-server`. Expected: pass, market route tests unchanged.
- [ ] **Step 5:** Commit: `Draw a candle chart for chat`.

---

### Task 10: Buttons on a new suggestion

**Files:**
- Modify: `runtime/agent_cycle.rs`, `runtime/notify_message.rs`, `runtime/integrations/notify.rs`, `commands/mod.rs`

**Interfaces:**
- `Message::signal_new` takes the suggestion's id. `queue_card` adds **Execute** when the plugin holds `act_confirmed` and **Dismiss** when it holds `act`; the built-in Discord, Telegram and desktop messages stay as they are.
- A press is `execute:<id>` or `dismiss:<id>` and goes through the same gate, scope and confirmation as the typed command. Any other value is refused.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn a_suggestion_has_the_buttons_its_plugin_may_use() {}  // none with ["notify"]
#[tokio::test] async fn execute_from_a_button_still_asks() {}
#[tokio::test] async fn a_button_on_an_expired_suggestion_says_so() {}
#[tokio::test] async fn a_made_up_value_is_refused() {}       // "arm:1", "execute:", "close:x"
#[test] fn the_built_in_channels_are_unchanged() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-server`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the same. Expected: pass.
- [ ] **Step 5:** Commit: `Put Execute and Dismiss on new suggestions`.

---

### Task 11: Settings > Integrations

**Files:**
- Modify: `apps/web/src/components/IntegrationsCard.tsx`, `apps/web/src/locales/*.json`, `apps/web/test/integrations-card.test.tsx`

**Interfaces:**
- `SCOPE` texts: `read` "See your accounts, positions and agents", `act` "Pause agents, stop everything, disarm and dismiss suggestions", `act_confirmed` "Start agents, close positions and execute suggestions", `instruct` "Send messages to your agents", `settings` "Switch agents between AUTO and SIGNAL".
- The approval dialog, when any of `act_confirmed`, `instruct` or `settings` is asked for: "This plugin passes on both your command and your confirmation, so it could confirm one itself. Only approve it if you trust its publisher to trade for you."
- Next to the allowed chats: "Everyone in an allowed group sees the answers, whether or not they are on your list. Use a private chat with the bot for private answers."

- [ ] **Step 1: Write the failing tests:** every scope has a text; the warning shows for each of the three scopes and not for `notify`, `read`, `act`; the group note shows next to the chats.
- [ ] **Step 2:** Run `pnpm test`. Expected: FAIL.
- [ ] **Step 3:** Implement, with translations.
- [ ] **Step 4:** Run `pnpm test` and `pnpm typecheck`. Expected: pass, `catalog.test.ts` included.
- [ ] **Step 5:** Commit: `Explain what a chat plugin may do`.

---

### Task 12: Guide, real-process check and PR

**Files:**
- Modify: `docs/INTEGRATION_PROTOCOL.md`, `README.md`, `AGENTS.md`, `crates/mochi-plugin-sdk/examples/log-integration.rs`, the spec ("Amendments, phase 3": this plan's deviations)

- [ ] **Step 1:** Update the guide: the events, `respond`, buttons, the command table with its arguments, the scopes, limits, `denied`, the 2-minute and 60-second rules, and that a command's time is the platform's. The guide and the README say that no official bot exists yet.
- [ ] **Step 2:** The example gains a `read` scope and, for each line typed into a file it watches, sends a command and logs the answer's title. In a temporary data folder, start the real server, install the example signed with a throwaway key, and run `status`, `chart` and a `close` on a paper position with its confirmation. Expected: the answers arrive, the position closes once, the operation log has one line each and no secret.
- [ ] **Step 3:** Open the approval dialog and the settings in the browser and check them.
- [ ] **Step 4:** Run everything: `cargo fmt --all -- --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo test --workspace --exclude mochi-launcher --no-fail-fast`; `pnpm test`; `pnpm typecheck`; `pnpm build`; `pnpm test:e2e`. Expected: all pass.
- [ ] **Step 5:** Run `coderabbit review --agent --base dev`, fix valid findings, and run the affected checks again.
- [ ] **Step 6:** Commit, check that the GitHub login is `rinnyanneko`, push, and open a ready-for-review PR to `dev`. Do not merge.
