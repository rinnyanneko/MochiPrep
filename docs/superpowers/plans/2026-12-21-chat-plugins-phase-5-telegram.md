# Chat plugins, phase 5: open commands, choosing from lists, and the Telegram plugin — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The owner can open chosen read commands to everyone in an allowed group or server (the market chart by default), on Discord and Telegram; and installs an official Telegram plugin from Settings, gives it a bot token, and then gets notifications and uses every chat command from Telegram, as they already can from Discord.

**Architecture:** A new program, `mochi-integration-telegram`, implements the SDK's `Integration` trait, like `mochi-integration-discord`. It reads updates by long polling `getUpdates` (MochiPrep runs at home and has no public address for a webhook) and posts through the Bot API. It decides nothing about a command: the core's command table does. Before it, the core learns which commands are open to people not on the list (Task 1) and tells plugins in `configure` (Task 2), and offers what a command can name: suggestions while typing on Discord, and buttons to choose from when a command is sent without it (Task 3); otherwise the core changes only where it names Discord: the catalog, the release workflows and the help on the plugin's page.

**Tech Stack:** Rust (tokio, reqwest, serde_json), Node release scripts, React + vitest.

**Spec:** `docs/superpowers/specs/2026-12-17-chat-integration-plugins-design.md`, its phase 2 to 4 amendments included.

**Phases:** 1 routing, 2 protocol and host, 3 command table, 4 Discord (merged: PR 65, 67, 68, 71), 5 Telegram (this plan).

## Who may use what (asked by the owner, 2026-12-21)

Three tiers, the same on Discord and Telegram:

| Tier | Commands | Default | The owner can |
|---|---|---|---|
| No risk | `chart` without an account (market only), `help` | open | close it |
| Low risk, read only | `status`, `positions`, `agents`, `agent`, `signals`, `trades` (new), `chart` with an account (shows its fills) | the list only | open each one |
| Moves or instructs | every `Act`, `ActConfirmed`, `Instruct` and `Settings` command | the list only | nothing: never open |

"Open" means: anyone **in a group or channel on the list** (owner's choice A). A private chat with someone not on the list, and any group not on the list, still get nothing. A button press needs the list, except one that runs an open read command (a chart or timeframe button, say). `help` is open whenever anything is: it lists only what that person may use.

The openable names are `chart`, `chart_account`, `status`, `positions`, `agents`, `agent`, `signals`, `trades`. The owner's choice is stored as `IntegrationAccess.open: Vec<String>`; an access row written before this phase has no `open` and reads as `["chart"]`.

## Choosing from a list (asked by the owner, 2026-12-21)

- **A command sent without what it must name** gets a card of buttons, one per choice, from the core, on every platform: `/agent`, `/pause`, `/start`, `/resume`, `/mode`, `/tell` → the agents; `/disarm`, `/positions` stay as they are (`positions` needs no account); `/dismiss`, `/execute` → the open suggestions; `/chart` → the symbols. Pressing one runs the command as if it had been typed with that choice, through the same gate, scope check and confirmation: `/start` and `/resume` still ask Confirm. `/tell`'s buttons answer with how to write it: `/tell <agent> <text>`. `/close` without everything it needs keeps its usage text.
- **A chart** has buttons `1h`, `4h`, `1d` under it (the one shown left out), when the value fits 64 bytes.
- **On Discord**, the `symbol`, `agent`, `account` and `signal` options suggest while typing (autocomplete): with nothing typed, the first 25; else those whose name or id contains what was typed, case ignored. Fixed choices (`timeframe`, `side`, `mode`) stay as they are.
- **Order:** symbols with an open position first, then those an agent trades, then every contract the chat accounts' exchanges list; agents, accounts and suggestions by name.
- **Someone not on the list** is offered only what the open commands can name: symbols, and accounts only with `chart_account` open. Never agents or suggestions.
- At most 25 choices; a choice's name at most 100 characters.

## Decisions

The owner reviews these with the plan; each changes what someone sees.

1. **No library, long polling.** `getUpdates` with a 50 second wait. The plugin needs a few calls and no cache; `reqwest` is already used. No webhook: it would need an address reachable from the internet.
2. **Strangers get nothing, and are not relayed** (spec: Telegram stays silent), except an open command in an allowed group. As on Discord since phase 4, the plugin drops the rest itself, so a flood never reaches the core; the operation log does not count what is dropped.
3. **Someone on the list in a group that is not** gets that group's id in a private message from the bot, not in the group. If they never started a chat with the bot, nothing is sent.
4. **The page shows who was turned away.** Telegram shows no user ids anywhere in its app, so finding one's own is the hardest step. The plugin's status lists the last 3 people who wrote to it privately and are not on the list, with name and id, for 10 minutes. Only the owner sees that page.
5. **A button press carries the time the plugin read it.** Telegram gives a message's time but not a press's. The core's own 60 second limit on a confirmation still holds, and confirmations do not survive a restart, so an old press cannot run anything.
6. **The command menu is set for each listed person's private chat and each allowed group only.** In an allowed group everyone sees the open commands, and each listed person sees all of them (scope `chat_member`). Others see no menu. Descriptions in English, Japanese (`ja`) and Traditional Chinese (`zh`: Telegram's language codes do not tell Traditional from Simplified).
7. **An answer replies to the command,** as a new message. A pressed card stays as it is, as on Discord (a "busy" answer must leave Confirm usable). While the core works, the chat shows "typing…".
8. **Another program reading the same bot** (Telegram's 409: a second copy, or a webhook set elsewhere) is reported in the status, and notifications keep going. The plugin never deletes a webhook: it may be the owner's other setup.
9. **One setting: the bot token.** No "answer only to me": Telegram has no message only one person in a group sees. Privacy is the private chat, as the spec says.
10. **Text goes with `entities`, not HTML.** A card is plain text plus bold ranges and mentions, so nothing needs escaping and cutting a long text cannot break markup.
11. **What people not on the list may ask is limited.** 5 a minute each, and 30 a minute for all of them together, per plugin; the first over-limit command of a person is told to slow down, the rest get nothing. A chart takes one of the plugin's `AT_ONCE` places like any other.
12. **The operation log does not name them.** It counts open commands from people not on the list, once a minute, as it counts strangers today; a person on the list is logged as now.
13. **Answers to them carry only buttons they may press.** A suggestion card shown to someone not on the list has no Execute or Dismiss button; a chart keeps its timeframe buttons.
14. **`/trades [account]`** shows the last 10 fills of the accounts chat commands can see (or of one), newest first: time, account, symbol, side, quantity, price, fee.
15. **On Discord, an open command is visible to everyone in the servers the bot is in** (`default_member_permissions` left out); the others stay hidden behind "0" as now. The bot registers its commands again when the open set changes. In a channel not on the list, an open command gets the same "not available here" as today.

## Commands on Telegram

`/<name> <args>`, args as typed after the name, passed as the protocol's one `args` string. In a group, `/<name>@<bot username>` too; one addressed to another bot is ignored. The names are the core's 18 (`help`, `status`, `positions`, `agents`, `agent`, `chart`, `signals`, `trades`, `pause`, `stop_all`, `disarm`, `dismiss`, `resume`, `start`, `close`, `execute`, `tell`, `mode`). Telegram's Start button sends `/start` with no agent, which the core answers with the command list.

## Global Constraints

- Bot API at `https://api.telegram.org/bot<token>/<method>`, JSON bodies, multipart only for `sendPhoto`.
- A token is used only if it matches `^[0-9]{1,20}:[A-Za-z0-9_-]{30,64}$`; anything else is refused before any request, so it can never change the path. The token goes only to `https://api.telegram.org`. HTTP redirects are not followed. The address can be changed only in a build with the `fake` feature, and then only to loopback.
- The token is in every request's address, so no request address, `reqwest::Error` text or Telegram answer text ever reaches a log, a status or an error text. Errors are mapped to fixed texts.
- `getUpdates`: `timeout` 50, `allowed_updates` `["message", "callback_query"]`, a 60 second client limit; every other call 10 seconds.
- Message text 4096, photo caption 1024, counted in UTF-16 units after entities, as are entity offsets. `callback_data` at most 64 bytes (the protocol already limits a button's value to that). Every message sets `link_preview_options: {"is_disabled": true}`.
- A message is never sent again after an unknown outcome (timeout, lost connection, 5xx): answer `unknown`. A 429 is a definite refusal: wait `parameters.retry_after` and send once more if that is at most 10 seconds, else answer `refused`.
- The plugin process stays under the 20 MiB gate of `PLUGIN_GATE_MIB`, measured on Windows x86_64.
- The integration protocol changes only by one field: `configure` gains `open: Vec<String>`, `#[serde(default)]`, so old and new cores and plugins still understand each other; `protocol_version` stays 1; `docs/integration-protocol.schema.json` is regenerated. The exchange protocol and `plugins.json` do not change.
- Defense in depth: a plugin relays someone not on the list only for an open name in an allowed group, and the core checks the same again. A list that cannot be read opens nothing (not `["chart"]`).
- CI never talks to Telegram. Tests wait for a signal or a request, never for a fixed time, and never block a runtime thread.
- Interface text goes through `t`/`msg`, with entries in `zh-Hant`, `zh-Hans` and `ja`.
- Before the PR: CodeRabbit CLI against `dev`, fix valid findings; the GitHub login is `rinnyanneko`; PR targets `dev`; do not merge.
- Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. The plugin restarts after relaying a command but before Telegram learned it was read, and Telegram sends it again: it runs once → Task 7, `a_redelivered_update_keeps_its_interaction`; Task 9, `a_command_telegram_sends_twice_runs_once`.
2. A group becomes a supergroup and its id changes: the status names the new id; nothing is posted to an id not on the list → Task 6, `a_migrated_group_is_named`.
3. A long card full of emoji: it fits 4096 UTF-16 units, every entity range stays inside the text → Task 4, `a_long_card_still_fits`.
4. Another copy of the bot is polling (409): notifications still go out, and the status says why → Task 6, `another_reader_is_reported_and_posting_goes_on`.
5. A token pasted with a space, a newline or `/` in it: refused, and no request is made → Task 5, `a_token_that_is_not_one_is_never_sent`.
6. `/status@SomeOtherBot` in an allowed group: not relayed → Task 4, `a_command_for_another_bot_is_ignored`.
7. Someone not on the list types `/chart BTC 1h Main` when only the market chart is open: no fills are shown → Task 1, `an_account_chart_needs_its_own_opening`.
8. A plugin from before this phase (no `open` in its code) under the new core, and the new plugin under an old core: both still work, opening nothing → Task 2, `configure_without_open_still_reads`.
9. A stranger presses a button on a card someone on the list was shown: nothing runs → Task 1, `a_press_always_needs_the_list`.
10. A choice button pressed long after, when that agent is gone: answered "not found", nothing else runs → Task 3, `an_old_choice_for_something_gone_is_refused`.
11. Discord asks for suggestions on every key: they never use up the command limit, and an answer later than 2.5 s gives Discord an empty list → Task 3, `suggestions_are_not_commands`; `a_slow_suggestion_answers_empty`.
12. The new Discord plugin under an old core that cannot suggest: options are plain text, commands work → Task 3, `without_suggest_options_are_typed`.

---

### Task 1: Open commands in the core, and /trades

**Files:**
- Modify: `crates/mochi-store/src/integrations.rs` (`IntegrationAccess.open`), `crates/mochi-server/src/runtime/integrations/{manage.rs,mod.rs,keeper.rs}`, `commands/{gate.rs,mod.rs,parse.rs,read.rs,reply.rs,words.rs}`
- Test: in those files, and `crates/mochi-server/tests/integration_commands.rs` (or the existing command test file)

**Interfaces:**
- `pub const OPENABLE: [&str; 8]` in `mochi-store` (the names above). `IntegrationAccess { users, chats, open }`; `Default` has `open: vec!["chart"]`; `IntegrationAccess::closed()` has none, and is what `admit` uses when the list cannot be read.
- `Gate::enter(&mut self, access, origin, ask: Asked<'_>, now_ms, at) -> Entry` where `Asked` is the command name (with `chart_account` when `chart` names an account) or a press. `Entry` gains `Open`: a person not on the list, in a listed group, asking an open name, within Decision 11's limits.
- `Admitted`/`Asked` carry `listed: bool`; a reply to someone not listed is built with no buttons.
- Settings to plugins (`keeper::Settings`) gain `open: Vec<String>`.
- `trades` joins `TABLE` as `("trades", "[account]", Scope::Read)`, with words in every locale.
- `PUT` access refuses an `open` name not in `OPENABLE`, or twice, with 400.

- [ ] **Step 1: Write the failing tests**

```rust
// gate.rs
#[test] fn an_open_command_is_run_for_anyone_in_a_listed_group() {}   // Entry::Open
#[test] fn an_open_command_is_denied_in_private_and_unlisted_groups() {}
#[test] fn a_closed_command_still_needs_the_list() {}                 // "status" not open → Denied
#[test] fn an_account_chart_needs_its_own_opening() {}                // chart_account not open → Denied; open → Open
#[test] fn a_press_always_needs_the_list() {}                         // a stranger's press of Execute, Confirm or pause:… in a listed group → Denied; of chart:… with chart open → Open
#[test] fn people_not_listed_are_limited_each_and_together() {}       // 6th of one person: SlowDown then Silent; 31st of all: Silent
// store
#[test] fn an_old_access_row_opens_the_market_chart() {}              // JSON without "open" → ["chart"]
// mod.rs / manage.rs
#[test] fn an_unreadable_list_opens_nothing() {}
#[test] fn only_openable_names_are_saved() {}                         // "close" → 400; "chart" twice → 400
// commands (through the runtime)
#[tokio::test] async fn help_lists_only_what_that_person_may_use() {}
#[tokio::test] async fn a_stranger_sees_no_buttons() {}               // signals opened: the card has no buttons
#[tokio::test] async fn trades_shows_the_last_fills_newest_first() {} // 12 fills → 10 rows, exact columns; one account; an unknown account
#[tokio::test] async fn open_commands_from_strangers_are_counted_not_named() {}  // the log has a count, no user id
```

- [ ] **Step 2:** Run `cargo test -p mochi-store integrations` and `cargo test -p mochi-server integrations`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the same commands. Expected: pass.
- [ ] **Step 5:** Commit: `Let the owner open read commands to everyone in a listed group`.

---

### Task 2: Open commands in the protocol, Discord and Settings

**Files:**
- Modify: `crates/mochi-plugin-protocol/src/integration.rs`, `tests/integration_wire.rs`, `docs/integration-protocol.schema.json`, `crates/mochi-plugin-sdk/src/integration.rs` (`Settings.open`), `crates/mochi-server/src/runtime/integrations/mod.rs` (send it), `crates/mochi-integration-discord/src/{plugin.rs,commands.rs,interactions.rs}` and its tests, `packages/shared` (`IntegrationAccess.open`), `apps/web/src/components/IntegrationPage.tsx`, `apps/web/test/integration-page.test.tsx`, `apps/web/src/locales/*.json`

**Interfaces:**
- `IntegrationRequest::Configure { config, users, chats, #[serde(default)] open: Vec<String> }`; `Debug` shows it. SDK `Settings { config, users, chats, open }`.
- Discord: a command from someone not on the list, in a listed channel, whose name (`chart_account` for a chart with an account) is in `open`, is acknowledged and relayed as a listed one is; a press never. `commands::definitions(open: &[String])` leaves `default_member_permissions` out for open names; the plugin registers again when `open` changes. `trades` joins its commands.
- Settings: under the access list, "Who else can use what": one switch per openable name, with its tier's sentence: "Anyone in a listed group or channel can use these. Commands that trade or talk to agents always need the list." Saved with the list.

- [ ] **Step 1: Write the failing tests**

```rust
// integration_wire.rs
#[test] fn configure_without_open_still_reads() {}       // old JSON → open empty; new JSON read by the old struct shape
// Discord
#[tokio::test] async fn an_open_command_from_anyone_in_a_listed_channel_is_relayed() {}
#[tokio::test] async fn a_closed_command_from_a_stranger_is_not_relayed() {}
#[tokio::test] async fn a_strangers_press_is_not_relayed() {}
#[test]        fn only_open_commands_are_visible_to_everyone() {}
#[tokio::test] async fn opening_a_command_registers_the_commands_again() {}
```
```ts
// integration-page.test.tsx
it('saves the commands opened to everyone with the list')
it('offers no switch for commands that trade')
```

- [ ] **Step 2:** Run `cargo test -p mochi-plugin-protocol`, `cargo test -p mochi-integration-discord --features fake`, `pnpm test -- integration`. Expected: FAIL.
- [ ] **Step 3:** Implement; regenerate the schema the way `INTEGRATION_PROTOCOL.md` says.
- [ ] **Step 4:** Run them again, plus `cargo test -p mochi-server --test discord_plugin` and `pnpm typecheck`. Expected: pass.
- [ ] **Step 5:** Commit: `Tell plugins which commands are open, and let the owner choose them`.

---

### Task 3: Choosing from a list

**Files:**
- Modify: `crates/mochi-plugin-protocol/src/integration.rs`, `tests/integration_wire.rs`, `docs/integration-protocol.schema.json`, `docs/INTEGRATION_PROTOCOL.md`, `crates/mochi-plugin-sdk/src/integration.rs`, `crates/mochi-plugin-host` (relay `suggest`), `crates/mochi-server/src/runtime/integrations/{mod.rs,commands/*}`, `crates/mochi-integration-discord/src/{plugin.rs,commands.rs,interactions.rs}` and its tests
- Create: `crates/mochi-server/src/runtime/integrations/commands/choices.rs`

**Interfaces:**
- Protocol, all additive (`protocol_version` stays 1):
  - `IntegrationRequest::Hello { protocol_version, #[serde(default)] features: Vec<String> }`; this core sends `["suggest"]`.
  - `IntegrationEvent::Suggest { origin: Origin, name: String, option: String, typed: String }`, sent only when `features` has `suggest`. `typed` at most 100 characters.
  - `Answer::Choices { choices: Vec<Choice> }`, `Choice { name: String, value: String }`, at most 25, `name` 1–100 characters, `value` 1–100 bytes; answered through `Respond` like a card.
- SDK: `EventSender::suggest(origin, name, option, typed)`; `Integration::hello` (or the SDK's serve loop) exposes `features` to the plugin.
- Core, `choices.rs`:
  - `fn choices(r: &Runtime, option: &str, typed: &str, open_only: bool) -> Vec<Choice>` in the order above.
  - `fn picker(command: &str, words) -> Option<Reply>`: the card of buttons for a command sent without what it must name. Its buttons' values are `<command>:<choice>` (≤ 64 bytes, else that choice is left out).
- `Asked::press` runs `<command>:<args>` for every name in `TABLE` as the typed command `<command> <args>` would run (scope, confirmation, gate kind by that command); `execute`, `dismiss`, `confirm`, `cancel` stay as they are.
- Suggestions go through `Gate::suggest(access, origin, at) -> bool`: the same who-may rules as commands, their own limit of 120 a minute a person, no log line, no `answered` entry.
- Discord: options `symbol`, `agent`, `account`, `signal` get `"autocomplete": true` only when the core said `suggest`; an autocomplete interaction (type 4) is relayed as `Suggest` and answered with type 8 within 2.5 s, else with no choices.

- [ ] **Step 1: Write the failing tests**

```rust
// integration_wire.rs
#[test] fn hello_without_features_still_reads() {}
#[test] fn choices_are_limited() {}                                // 26 choices, a 101-character name, an empty value → refused
// core
#[test] fn agents_are_offered_with_nothing_typed() {}              // every agent, by name, ≤ 25
#[test] fn symbols_with_a_position_come_first() {}
#[test] fn a_stranger_is_offered_only_what_is_open() {}            // symbols; accounts only with chart_account; never agents
#[tokio::test] async fn a_command_without_its_agent_offers_the_agents() {}  // /agent → buttons agent:<id>
#[tokio::test] async fn a_chosen_start_still_asks_to_confirm() {}  // press start:<id> → the Confirm card, nothing started
#[tokio::test] async fn a_chosen_tell_explains_how() {}
#[tokio::test] async fn a_chart_offers_other_timeframes() {}       // 4h chart → 1h and 1d buttons
#[tokio::test] async fn an_old_choice_for_something_gone_is_refused() {}
#[test]        fn suggestions_are_not_commands() {}                // 100 suggestions, then a command still runs; nothing logged
// Discord
#[tokio::test] async fn typing_an_option_asks_the_core() {}        // type 4 → Suggest → type 8 with the choices
#[tokio::test] async fn a_slow_suggestion_answers_empty() {}
#[test]        fn without_suggest_options_are_typed() {}           // no autocomplete in the definitions
```

- [ ] **Step 2:** Run `cargo test -p mochi-plugin-protocol`, `cargo test -p mochi-server integrations`, `cargo test -p mochi-integration-discord --features fake`. Expected: FAIL.
- [ ] **Step 3:** Implement; regenerate the schema.
- [ ] **Step 4:** Run them again, plus `cargo test -p mochi-server --test discord_plugin`. Expected: pass.
- [ ] **Step 5:** Commit: `Offer what a command can name, as suggestions and as buttons`.

---

### Task 4: The crate, the manifest, the cards and the commands

**Files:**
- Create: `crates/mochi-integration-telegram/{Cargo.toml,manifest.json}`, `src/{lib.rs,message.rs,commands.rs}`
- Modify: root `Cargo.toml` (workspace member)

**Interfaces:**
- `manifest.json`: kind `integration`, id `telegram`, name `Telegram`, the workspace version, protocol 1, one config field `token` ("Bot token", secret, help: "From @BotFather: /newbot, or /token for a bot you have"), translated into `zh-Hant`, `zh-Hans`, `ja`; domain `api.telegram.org`; all six scopes. `lib.rs` reads it with `mochi_plugin_sdk::built_manifest(include_str!(...))`.
- Produces:

```rust
// message.rs
pub enum Ping<'a> { None, Users(&'a [(String, String)]) }   // (user id, name)
/// The text and entities of a card; `max` is 4096, or 1024 for a caption.
pub fn text(card: &Card, ping: Ping<'_>, max: usize) -> (String, Vec<Value>);
/// The `reply_markup` for its buttons, rows of 2; None without buttons.
pub fn keyboard(card: &Card) -> Option<Value>;
// commands.rs
/// setMyCommands bodies for one scope: [(language_code or None, commands)].
pub fn definitions() -> Vec<(Option<&'static str>, Value)>;
/// "/close@bot Main BTC long" → ("close", "Main BTC long"). None for no command, another bot, a name of no command.
pub fn read(text: &str, bot_username: &str) -> Option<(String, String)>;
```

A card's text: `<mark> <title>` in bold, then `name: value` per field with the value in bold, then the note; a ping adds one line of mentions first, each a `text_link` entity to `tg://user?id=<id>` over the person's name.

- [ ] **Step 1: Write the failing tests**

```rust
// message.rs
#[test] fn a_card_is_text_with_bold_ranges() {}      // exact text; entity offsets and lengths in UTF-16
#[test] fn a_long_card_still_fits() {}               // 20 fields of "😀" × 1000, note "x" × 2000: ≤ 4096 units, ends "…",
                                                     // every entity inside the text; with max 1024 too
#[test] fn card_text_is_never_markup() {}            // "<b>&amp;</b> *_`" comes out as typed; no parse_mode in any body
#[test] fn only_a_ping_mentions() {}                 // Ping::None: no text_link; Users([("42","Ann")]): "Ann" linked to tg://user?id=42
#[test] fn buttons_keep_their_value() {}             // callback_data == value; 3 buttons make rows of 2 and 1
// commands.rs
#[test] fn every_command_is_defined() {}             // the 18 names, in each of the 3 languages and the default
#[test] fn definitions_fit_telegram() {}             // names ^[a-z0-9_]{1,32}$, descriptions 1..=256 characters
#[test] fn a_command_and_its_args_are_read() {}      // "/close Main BTC long", "/close@MochiBot  Main", "/tell a\nb" keeps the newline
#[test] fn a_command_for_another_bot_is_ignored() {} // "/status@OtherBot" → None; bot names compare without case
#[test] fn plain_text_is_not_a_command() {}          // "status", "/", "/unknown", "/STATUS" → None
// lib.rs
#[test] fn the_manifest_is_valid() {}                // parses, version == CARGO_PKG_VERSION, every text translated
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-telegram`. Expected: does not compile.
- [ ] **Step 3:** Implement. Cutting goes field by field, then character by character, leaving room for "…"; entities are built after the cut, so none can point past the end.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Show cards and commands the way Telegram takes them`.

---

### Task 5: The Bot API client and a fake Telegram

**Files:**
- Create: `crates/mochi-integration-telegram/src/{api.rs,fake.rs}` (`fake` behind the feature of that name), `tests/api.rs`

**Interfaces:**

```rust
pub struct Api { /* client, base, token: Zeroizing<String>, limits */ }
pub enum Failure { Unauthorized, Conflict, Refused { status: u16, code: Option<i64> }, Migrated(String), Unknown }  // no Telegram text inside
pub struct Me { pub id: String, pub username: String }
pub struct Chat { pub name: String, pub private: bool }
impl Api {
    pub fn new(base: Base, token: Zeroizing<String>) -> Result<Api, Failure>;   // a token of the wrong shape → Unauthorized
    pub async fn me(&self) -> Result<Me, Failure>;                               // getMe
    pub async fn updates(&self, offset: i64) -> Result<Vec<Value>, Failure>;     // getUpdates
    pub async fn chat(&self, id: &str) -> Result<Chat, Failure>;                 // getChat
    pub async fn set_commands(&self, scope: &Value, language: Option<&str>, all: &Value) -> Result<(), Failure>;
    pub async fn send(&self, body: &Value) -> Result<(), Failure>;              // sendMessage
    pub async fn send_photo(&self, body: &Value, png: Vec<u8>) -> Result<(), Failure>;
    pub async fn typing(&self, chat: &str) -> Result<(), Failure>;              // sendChatAction
    pub async fn answer_press(&self, id: &str) -> Result<(), Failure>;          // answerCallbackQuery, no text
}
impl From<Failure> for IntegrationError   // fixed texts; 403: "This person has not started a chat with the bot, or blocked it"
```

`Migrated` carries `parameters.migrate_to_chat_id`. `fake::FakeTelegram` serves the Bot API on loopback under any `/bot<token>/`, records every request, and can be told: refuse the token (401), answer a method with a status and body, hold a reply until released, queue updates, answer `getUpdates` with 409, drop the socket.

- [ ] **Step 1: Write the failing tests** (`tests/api.rs`)

```rust
#[tokio::test] async fn a_message_is_posted_once() {}         // path /bot<token>/sendMessage, JSON body
#[tokio::test] async fn a_short_rate_limit_is_waited_out() {} // 429 retry_after 1, then 200 → two requests, Ok
#[tokio::test] async fn a_long_rate_limit_is_refused() {}     // retry_after 60 → one request, Refused { status: 429, .. }
#[tokio::test] async fn an_unknown_outcome_is_not_sent_again() {}  // 502, a held reply, a dropped socket → one request each, Unknown
#[tokio::test] async fn a_photo_goes_with_its_caption() {}    // multipart: chat_id, caption, caption_entities, photo as image/png, same bytes
#[tokio::test] async fn a_redirect_is_not_followed() {}       // 302 to a second listener: it sees no request
#[tokio::test] async fn a_migrated_chat_is_reported() {}      // 400 with migrate_to_chat_id → Migrated("-100…")
#[test]        fn a_token_that_is_not_one_is_never_sent() {} // "1:abc def…", "1:…\n", "1:…/x", "../1:…", "" → Unauthorized from new()
#[test]        fn a_failure_never_names_the_token() {}       // Debug and text of every Failure and IntegrationError
#[test]        fn only_telegram_gets_the_token() {}           // http://, api.telegram.org.evil.example, user@host → refused
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-telegram --features fake --test api`. Expected: does not compile.
- [ ] **Step 3:** Implement. Map every `reqwest::Error` to `Unknown` or `Refused` without keeping it. `multipart` is a `reqwest` feature asked for by this crate only. Time limits are fields of `Api`.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Talk to the Telegram Bot API, and test it against a fake`.

---

### Task 6: Reading updates

**Files:**
- Create: `crates/mochi-integration-telegram/src/poll.rs`, `tests/poll.rs`

**Interfaces:**

```rust
pub enum Signal { Ready, Lost, Conflict, Refused(&'static str), Migrated { from: String, to: String }, Update(Value) }
/// Reads until dropped. Ends by itself only after `Refused`.
pub async fn run(api: Arc<Api>, out: mpsc::Sender<Signal>);
```

- The offset is the last `update_id` + 1, asked for only after the update was handed on, so a crash re-reads it (Task 7 keeps that harmless).
- A failed read sends `Lost` once, then waits the SDK's `feed::backoff`, reset after 60 healthy seconds; the next good read sends `Ready`.
- 401 is final: `Refused("Telegram does not accept this bot token")`. 409 sends `Conflict` and is tried again every 60 seconds.
- A message with `migrate_to_chat_id` sends `Migrated`.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn updates_are_read_in_order_and_confirmed() {}  // the second read asks offset = last + 1
#[tokio::test] async fn a_lost_connection_is_retried() {}             // Lost once, then Ready, no update lost
#[tokio::test] async fn a_refused_token_stops_and_says_so() {}        // 401 → Refused, and no second read
#[tokio::test] async fn another_reader_is_reported_and_posting_goes_on() {}  // 409 → Conflict; a send through the same Api still works
#[tokio::test] async fn a_migrated_group_is_named() {}                // → Migrated { from, to }
#[tokio::test] async fn an_unreadable_update_is_skipped() {}          // and the offset still moves past it
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-telegram --features fake --test poll`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Read updates from Telegram`.

---

### Task 7: Settings, destinations and notifications

**Files:**
- Create: `crates/mochi-integration-telegram/src/{plugin.rs,main.rs}`, `tests/serve.rs`

**Interfaces:**
- Produces `pub struct Telegram` implementing `Integration`, with `Telegram::new(Options)`; `main.rs` runs it on one thread (`current_thread`) and reads `MOCHI_TELEGRAM_FAKE` only with the `fake` feature, like Discord's. `Options` holds the address, the time limits and the 60 second check.
- Destinations: `dm:<user id>` for each listed user ("<name> (private)", `private: true`) and `<chat id>` for each allowed group ("<title>"), all offering `on` and `ping`. Names come from `getChat`; one that fails keeps the place, named by its id.
- An interaction id is `<bot id>:<update_id>`: the same update read twice has the same id, which the core answers only once.

On `configure`, the plugin answers at once, then works in its own task: `getMe`, set the command menus (Decision 6), look up the places, start reading, report `connected`. The same token again keeps reading and only looks up the places and menus again, then reports `connected` so the core asks for destinations. Something that is not right is named in the status reason and checked again every 60 seconds: menus that could not be set, a listed person who has not started a chat with the bot (403 or 400 "chat not found"), a group the bot is not in, a migrated group with its new id, another reader (409), and the people turned away (Decision 4).

`deliver`: `on` to a person sets `disable_notification: true`, `ping` to a person sets it `false`; `on` to a group mentions no one, `ping` to a group mentions `users` (names from the lookup, else the id). A destination that is not allowed now is `Invalid`.

- [ ] **Step 1: Write the failing tests** (through `IntegrationPipe` and `FakeTelegram`)

```rust
#[tokio::test] async fn it_connects_and_lists_its_places() {}
#[tokio::test] async fn a_private_message_is_silent_unless_it_pings() {}   // disable_notification true, then false
#[tokio::test] async fn a_group_ping_mentions_the_given_users() {}
#[tokio::test] async fn a_place_that_is_not_allowed_gets_nothing() {}      // Invalid, and no request
#[tokio::test] async fn a_wrong_token_is_refused_and_a_new_one_works() {}  // 401 → refused; configure → connected, same process
#[tokio::test] async fn a_new_access_list_keeps_reading() {}               // one reader; `connected` twice; new destinations and menus
#[tokio::test] async fn a_group_menu_shows_open_commands_to_all() {}       // scope chat: open ones; chat_member per listed user: all
#[tokio::test] async fn another_token_replaces_the_reader() {}             // nothing more uses the old token
#[tokio::test] async fn a_person_who_never_wrote_to_the_bot_is_named() {}
#[tokio::test] async fn people_turned_away_are_shown_to_the_owner() {}     // last 3, name and id, gone after 10 min and once listed
#[tokio::test] async fn a_redelivered_update_keeps_its_interaction() {}    // the same update after a restart: the same id
#[tokio::test] async fn it_writes_no_secret() {}                           // stdout and every status, after failures of each kind
#[test]        fn the_program_ends_when_its_input_does() {}                // the real binary: exits 0, nothing on stderr
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-telegram --features fake --test serve`. Expected: does not compile.
- [ ] **Step 3:** Implement. Menus: `deleteMyCommands` on the default scope, then `setMyCommands` with scope `{"type": "chat", "chat_id": …}` per listed user and allowed group, per language of Decision 6.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Post notifications to Telegram`.

---

### Task 8: Commands and answers

**Files:**
- Create: `crates/mochi-integration-telegram/src/updates.rs`, `tests/commands.rs`
- Modify: `src/plugin.rs`

**Interfaces:**

```rust
pub enum Asked { Command { name: String, args: String }, Press { value: String, id: String } }
pub struct Incoming { pub origin: Origin, pub asked: Asked, pub reply_to: Option<i64> }
/// An update → what was asked, if it is a command or a press. `now_ms` is used for a press only.
pub fn read(update: &Value, me: &Me, now_ms: i64) -> Option<Incoming>;
/// Answers waiting: each for 15 minutes, at most 1000, the oldest given up first.
pub struct Open { /* interaction → (chat, reply_to) */ }
```

- `origin.user` is `from.id`; `chat` is `chat.id`; `private` is `chat.type == "private"`; `sent_at_ms` is `date` × 1000 for a message and `now_ms` for a press (Decision 5).
- Listed user in a private chat or an allowed group, or anyone in an allowed group giving an open command (`chart_account` for a chart with an account, read as Task 1 does): send `typing`, put it in `Open`, relay. A press is answered with `answerCallbackQuery` first, always, so the button stops spinning.
- Anyone else: nothing, and not relayed. A listed user's command in a group not on the list: the group's id by private message (Decision 3), at most once a minute per group.
- `respond`: a card is a new message replying to `reply_to` (`allow_sending_without_reply`), with its buttons; with an image, `sendPhoto` with the card as caption when it fits 1024, else the photo with the title, then the card. `Denied`: nothing is sent. An interaction not in `Open` is `Invalid`.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn a_command_is_relayed_with_its_origin() {}      // exact Origin, name and args; typing sent
#[tokio::test] async fn a_stranger_gets_nothing() {}                   // private and group: no request to Telegram, no event
#[tokio::test] async fn anyone_in_an_allowed_group_may_use_an_open_command() {}  // relayed; a closed one is not; nor in another group
#[tokio::test] async fn a_listed_user_in_another_group_gets_its_id_privately() {}  // once a minute; nothing in the group
#[tokio::test] async fn a_press_is_answered_then_relayed() {}         // answerCallbackQuery first; value unchanged; card not edited
#[tokio::test] async fn a_strangers_press_only_stops_the_spinner() {} // answered, not relayed
#[tokio::test] async fn an_answer_replies_to_the_command() {}         // reply_parameters, buttons; a second respond is Invalid
#[tokio::test] async fn a_bare_agent_command_gets_buttons_of_agents() {}  // through the core: /agent → buttons; a press → the agent
#[tokio::test] async fn a_chart_is_a_photo() {}                       // short card: one sendPhoto; long card: photo, then message
#[tokio::test] async fn a_denial_sends_nothing() {}
#[tokio::test] async fn a_new_access_list_keeps_open_answers() {}     // configure between the command and its respond
#[tokio::test] async fn a_slow_answer_delays_no_other() {}            // one held sendMessage, a second command still relayed
#[test]        fn an_odd_update_is_not_read() {}                      // no from, an edited message, a channel post, a press without data
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-telegram --features fake --test commands`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-integration-telegram --features fake`. Expected: pass.
- [ ] **Step 5:** Commit: `Take commands and button presses from Telegram`.

---

### Task 9: Catalog, release, Settings and the owner's guide

**Files:**
- Modify: `scripts/plugins-catalog.mjs` and its test, `scripts/dev-update.test.mjs`, `.github/workflows/{build,release}.yml`, `apps/web/src/components/IntegrationPage.tsx`, `apps/web/test/integration-page.test.tsx`, `apps/web/src/locales/*.json`, `crates/mochi-plugin-sdk/src/lib.rs` (its manifest test also reads Telegram's)
- Create: `docs/TELEGRAM.md`, `crates/mochi-server/tests/telegram_plugin.rs`

**What changes:**
- `INTEGRATION_IDS = ['discord', 'telegram']`. Build and Dev workflows build, pack and sign `telegram-<triple>.mochiplugin` wherever they do Discord's; the release workflow uploads it.
- On the official Telegram plugin's page, at **People**: "Write to your bot in a private chat. You will appear in the plugin's status with your id; add it here." and a link to the guide. In **Chats**: "A group's id starts with -. Send any command there and the bot tells you the id privately."
- `docs/TELEGRAM.md` (for the owner): create the bot with @BotFather, copy the token, install and approve the plugin, start a private chat, add yourself, add a group, choose notifications, the commands, what others in a group see, privacy mode, another program reading the bot, and revoking a leaked token with /revoke.
- `telegram_plugin.rs` joins the real core, the real plugin and the fake Telegram.

- [ ] **Step 1: Write the failing tests**

```js
// plugins-catalog.test.mjs
test('the integration catalog lists discord and telegram, and the exchange catalog neither')
```
```ts
// integration-page.test.tsx
it('explains where Telegram ids come from, only for the official plugin')
```
```rust
// telegram_plugin.rs
#[tokio::test] async fn a_position_is_closed_from_telegram() {}       // /close → prompt with two buttons → Confirm → one close, one answer
#[tokio::test] async fn every_telegram_command_is_one_the_core_knows() {}  // each is relayed and none is answered as unknown
#[tokio::test] async fn a_command_telegram_sends_twice_runs_once() {} // the same update read again after a plugin restart
#[tokio::test] async fn a_new_suggestion_can_be_executed_from_telegram() {}
```

- [ ] **Step 2:** Run `node --test scripts/plugins-catalog.test.mjs`, `pnpm test -- integration` and `cargo test -p mochi-server --test telegram_plugin`. Expected: FAIL.
- [ ] **Step 3:** Implement, with the three translations.
- [ ] **Step 4:** Run them again, plus `node --test "scripts/*.test.mjs"`, `pnpm typecheck` and `cargo test -p mochi-server --test integration_catalog`. Expected: pass.
- [ ] **Step 5:** Commit: `Install Telegram from Settings, with the steps to set it up`.

---

### Task 10: The documents, the checks and the PR

**Files:**
- Modify: `docs/INTEGRATION_PROTOCOL.md` (status), `AGENTS.md`, `README.md`, `docs/dev/ROADMAP.md`, the spec (an "Amendments, phase 5" section with the tiers, choosing from a list and the decisions above), `docs/DISCORD.md` (open commands)

- [ ] **Step 1:** Update the documents. Claim only what was run.
- [ ] **Step 2:** Run every check: `cargo fmt --all --check`; `cargo clippy --workspace --exclude mochi-launcher --all-targets -- -D warnings`; `cargo test --workspace --exclude mochi-launcher`; `pnpm test`; `pnpm typecheck`; `node --test "scripts/*.test.mjs"`; `pnpm test:e2e`. Expected: pass.
- [ ] **Step 3:** Build the plugin in release and, with nothing else running, measure its memory while reading from the fake. Expected: at most 20 MiB working set.
- [ ] **Step 4: Live check with the owner.** Start a separate backend with its own data folder and port, never the owner's installed app. The owner creates a test bot and types its token into Settings themselves. Check: a second account not on the list using `/chart` in an allowed group and Discord server, and being refused `/status`; Discord suggesting agents and symbols while typing; `/agent` and `/chart` alone on Telegram giving buttons, and a chart's timeframe buttons; finding one's id through the status, `/status` in a private chat, the menu, `/chart`, a confirmation on a paper account, a silent and a sounding private notification, a group ping, a stranger getting nothing, and the group id sent privately. Write down anything not tried in the PR. Afterwards, delete the test data and remind the owner to revoke the test token.
- [ ] **Step 5:** CodeRabbit CLI against `dev`; fix valid findings; check the GitHub login; push; open the PR to `dev`. Do not merge.

## After this phase

- The next Dev build after the merge publishes the Telegram plugin in `dev/integrations.json`; a release adds it to `integrations.json`.
- The built-in Telegram notification channel stays, with its own ping list, as the built-in Discord webhook does.
