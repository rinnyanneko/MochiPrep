# Chat plugins, phase 4: plugin settings pages and the Discord plugin — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Each integration plugin has a settings page of its own, made of what the plugin declares. The owner installs an official Discord plugin from Settings, gives it a bot token, and then gets notifications and uses every chat command from Discord.

**Architecture:** A plugin's signed manifest declares its settings (text, number, switch, choice, with headings, help and translations), and MochiPrep draws and checks them; a plugin never supplies a page. A new program, `mochi-integration-discord`, implements the SDK's `Integration` trait. It keeps one gateway connection for slash commands and button presses, and posts through Discord's REST API. It decides nothing about a command: the core's command table does, as in phase 3. The core gains a second signed catalog, `integrations.json`, with an Install button.

**Tech Stack:** Rust (tokio, reqwest, tokio-tungstenite, serde_json), Node release scripts, React + vitest.

**Spec:** `docs/superpowers/specs/2026-12-17-chat-integration-plugins-design.md`, its phase 4 amendments included.

**Phases:** 1 routing, 2 protocol and host, 3 command table (merged: PR 65, 67, 68), 4 Discord (this plan), 5 Telegram.

## Decisions

1. **No Discord library.** The plugin needs one socket, a few REST calls and no cache. `tokio-tungstenite` and `reqwest` are already in the workspace; serenity or twilight would add many crates and memory for features not used.
2. **Every command is acknowledged before it is relayed.** Discord gives 3 seconds; a chart or an order takes longer. The plugin first defers ("thinking…"), and relays only when Discord accepted that. A person who saw "The application did not respond" can safely type it again: the first one never ran.
3. **Someone not on the list is answered by the plugin itself,** with an ephemeral "Not available", and is not relayed. So a flood from strangers never reaches the core or the plugin's table of open answers. Someone on the list in a channel that is not is told that channel's id, ephemerally, so the owner can add it.
4. **An answer is always a new message.** A pressed button's card stays as it is: a press answered "busy" must leave Confirm usable, and Execute on a notification must not replace it. A used button answers that it was used.
5. **Commands are global, with real options** (`/close account: symbol: side:`), joined with spaces into the protocol's one `args` string. Descriptions are in en, zh-TW, zh-CN and ja, and Discord shows each reader their own.
6. **The plugin checks the bot's place by itself.** If the bot is in no server, its status says so with the invite link; if it cannot see an allowed channel, the status names it. Both are checked again every 60 seconds until they are right.
7. **The built-in webhook keeps its own ping list.** It works without the plugin, and sharing would change what current setups send. This settles what phase 2 left open.
8. **A catalog install is an upload.** It goes through the same checks and the same approval dialog, which for an official plugin is one click.
9. **A plugin declares its settings; MochiPrep draws them** (owner, 2026-12-20). A page of the plugin's own was not chosen: embedding one means loosening `frame-src 'none'`, and it could imitate MochiPrep and ask for the master password.
10. **Discord's own options:** "Answer only to me in channels" (off, so the owner's earlier choice that everyone in an allowed channel sees the answers stays the default) and the timeframe `/chart` uses when none is given.

## Commands on Discord

`?` marks an optional one.

| command | options, in the order they are joined |
| --- | --- |
| `help`, `status`, `agents`, `signals`, `stop_all` | none |
| `positions` | `account`? |
| `agent`, `pause`, `start`, `resume` | `agent` |
| `chart` | `symbol`, `timeframe`? (choices `1m`, `5m`, `15m`, `1h`, `4h`), `account`? |
| `disarm` | `account` |
| `dismiss`, `execute` | `signal` |
| `close` | `account`, `symbol`, `side`? (choices `long`, `short`) |
| `tell` | `agent`, `text` (max 2000) |
| `mode` | `agent`, `mode` (choices `signal`, `auto`) |

## Global Constraints

- API version 10: `https://discord.com/api/v10`, `wss://gateway.discord.gg/?v=10&encoding=json`. `User-Agent: DiscordBot (https://github.com/rinnyanneko/MochiPrep, <version>)`.
- The bot token goes only to `https://discord.com` and to `wss://` hosts that are `discord.gg` or end in `.discord.gg`; any other `resume_gateway_url` is ignored. HTTP redirects are not followed. Addresses can be changed only in a build with the `fake` feature, and then only to loopback.
- The token, interaction tokens, request addresses, message texts and Discord's raw answers never reach a log, a status or an error text.
- `allowed_mentions` is in every message: `{"parse": []}`, with `users` only for a ping. Every text from a card is escaped.
- A message is never sent again after an unknown outcome (timeout, lost connection, 5xx): answer `unknown`. A 429 is a definite refusal: wait its `retry_after` and send once more if that is at most 10 seconds, else answer `refused`.
- Intents: 0. The documentation says `INTERACTION_CREATE` needs none but not that 0 is accepted; the live check in Task 9 proves it. If Discord closes with 4013, use `GUILDS` (1).
- Discord allows 1000 identifies a day: at most 10 in an hour at normal backoff, after that one per 2 minutes.
- Embed limits after escaping, counted in UTF-16 units: title 256, field name 256, value 1024, description 4096, 25 fields, 6000 in all. Button label 80, `custom_id` 100, 5 buttons per row.
- The plugin process stays under the 20 MiB gate of `PLUGIN_GATE_MIB`, measured on Windows x86_64.
- The integration protocol changes only in the manifest (Task 1) and stays version 1: no official integration has shipped. The exchange protocol, its schema and `plugins.json`, which released builds read, do not change.
- A secret's value never leaves the core except to its plugin. Every text a plugin declares is shown as plain text, inside the plugin's own part of its page.
- CI never talks to Discord. Tests wait for a signal or a message, never for a fixed time, and never block a runtime thread.
- Interface text goes through `t`/`msg`, with entries in `zh-Hant`, `zh-Hans` and `ja`.
- Before the PR: CodeRabbit CLI against `dev`, fix valid findings; the GitHub login is `rinnyanneko`; PR targets `dev`; do not merge.
- Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. The gateway drops and resumes, and Discord replays an old command: it is not run → Task 6, `a_command_discord_no_longer_waits_for_is_not_relayed`.
2. A long answer full of `*` and `_` doubles in length when escaped: Discord must still accept it, and no escape may be cut in half → Task 2, `an_escaped_card_still_fits`.
3. The owner saves the access list while commands are open: the connection and the open answers survive → Task 6, `a_new_access_list_keeps_open_answers`.
4. Discord refuses the token for good: no retry loop, and a corrected token works without a restart → Task 4, `a_refused_token_stops_and_says_so`; Task 5, `a_wrong_token_is_refused_and_a_new_one_works`.
5. An update declares a saved secret as not secret: its value is not shown or written to a log → Task 1, `a_secret_never_becomes_readable`.
6. The core never answers (rate limit, plugin queue full): "thinking…" does not stay behind → Task 6, `an_unanswered_command_is_cleaned_up`.

---

### Task 1: A settings page for each plugin

**Files:**
- Modify: `crates/mochi-plugin-protocol/src/integration.rs`, `tests/integration_wire.rs`, `docs/integration-protocol.schema.json` (generated), `docs/INTEGRATION_PROTOCOL.md`, `crates/mochi-plugin-sdk/examples/log-integration.rs`, `crates/mochi-server/src/runtime/integrations/{config,manage,mod}.rs`, `packages/shared/src/domain.ts`, `apps/web/src/components/IntegrationsCard.tsx`, `apps/web/src/locales/*.json`
- Create: `apps/web/src/components/IntegrationPage.tsx`, `apps/web/test/integration-page.test.tsx`
- Test: `crates/mochi-server/tests/integrations.rs`

**Interfaces:**
- `ConfigField` gains these, all optional in JSON, so a phase 2 manifest reads as before:

```rust
#[serde(rename = "type")] pub kind: FieldKind,   // text (default) | number | toggle | select
pub optional: bool,                // may stay empty; only for text and number
pub default: Option<String>,       // needed for toggle and select, refused for a secret
pub help: Option<String>,          // under the field
pub section: Option<String>,       // a heading; starts a group at this field
pub options: Vec<FieldOption>,     // select only: { value, label }
pub min: Option<i64>, pub max: Option<i64>,   // number only
```

- `IntegrationManifest` gains `translations: BTreeMap<String, BTreeMap<String, String>>`: locale (`zh-Hant`, `zh-Hans`, `ja`) → the English text → its translation. It covers labels, help, sections and option labels. A missing one is shown in English.
- Values stay strings on the wire, so `configure` does not change: a toggle is `true` or `false`, a number a whole decimal number. The core sends a default for what the owner never set, or for a saved value the manifest no longer allows.
- `IntegrationView.configFields` carries the new fields, plus `translations` and `values`: the saved values of fields that are **not** secret. `configured` stays, for secrets.
- `PUT /api/integrations/{id}/config`: an empty value clears an optional field. A value of the wrong kind, outside `min` and `max`, or not among the options is a 400 that names the field's label.

Limits, checked before approval: 16 fields, labels, headings and option labels 64 characters, help 300, 2 to 20 options, option values 1 to 64 printable ASCII characters, translations only for texts the manifest has, no control characters anywhere. A default must be a value its field accepts. `secret` goes only with `text`.

**The pages:**
- **Settings > Integrations** lists the plugins: name, version, state, connection, a warning when something is needed, and **Settings**, which opens the plugin's page. Upload, and from Task 7 the official ones to install, stay here.
- A plugin's page has a way back and these parts, in this order: state with on/off and Retry; **Plugin settings**, the declared fields with one Save; **People** and **Chats**; permissions, sites, publisher key and Remove. Only the second part shows texts from the plugin, and for a third-party plugin it says so.
- Going back or to another tab keeps what was typed and not saved.

- [ ] **Step 1: Write the failing tests**

```rust
// integration_wire.rs
#[test] fn a_phase_2_manifest_reads_as_before() {}      // and encodes to the same JSON
#[test] fn a_field_of_each_kind_round_trips() {}
// config.rs, manage.rs (unit)
#[test] fn defaults_are_sent_until_the_owner_chooses() {}
#[test] fn a_value_no_longer_offered_falls_back_to_the_default() {}
#[test] fn only_a_required_field_without_a_default_is_missing() {}
#[test] fn a_manifest_with_unusable_settings_is_refused() {}   // each limit above, a default of the wrong kind, min > max,
                                                               // a secret toggle, a translation of a text it does not have
// tests/integrations.rs
#[tokio::test] async fn plain_settings_are_shown_and_secrets_are_not() {}   // in the list, after a save and after a restart
#[tokio::test] async fn a_wrong_value_is_refused_and_nothing_is_saved() {}
#[tokio::test] async fn an_optional_setting_can_be_cleared() {}
#[tokio::test] async fn a_secret_never_becomes_readable() {}   // 1.0 secret, 1.1 not: the saved value is dropped, and no answer has it
#[tokio::test] async fn settings_are_not_shown_while_locked() {}
```
```ts
// integration-page.test.tsx
it('draws every kind of field with its saved value or default')
it('saves only what changed, and never sends an untouched secret')
it('shows the translation for the language in use, else English')
it('shows a plugin text as text, not as a link or markup')
it('keeps what was typed when going back to the list')
it('keeps access, permissions and removal outside the plugin part')
```

- [ ] **Step 2:** Run `cargo test -p mochi-plugin-protocol -p mochi-server --test integration_wire --test integrations` and `pnpm test -- integration`. Expected: does not compile; FAIL.
- [ ] **Step 3:** Implement. Regenerate the schema with `MOCHI_UPDATE_SCHEMA=1 cargo test -p mochi-plugin-protocol`. The example plugin declares a toggle, "Log the fields too".
- [ ] **Step 4:** Run both again, the whole `cargo test -p mochi-server -p mochi-plugin-protocol -p mochi-plugin-sdk -p mochi-plugin-host`, `pnpm test`, `pnpm typecheck`, and `git diff --exit-code docs/plugin-protocol.schema.json`. Expected: pass, no diff.
- [ ] **Step 5:** Look at the page with the example plugin installed, in a narrow and a wide window and in zh-Hant.
- [ ] **Step 6:** Commit: `Give each integration plugin a settings page`.

---

### Task 2: The crate, the manifest, the cards and the command list

**Files:**
- Create: `crates/mochi-integration-discord/{Cargo.toml,manifest.json}`, `src/{lib.rs,message.rs,commands.rs}`

**Interfaces:**
- `manifest.json`: kind `integration`, id `discord`, name `Discord`, the workspace version, protocol 1, config fields `token` ("Bot token", secret, with help saying where in the Developer Portal it is), `private_answers` (toggle, default `false`, "Answer only to me in channels") and `timeframe` (select `1m` to `4h`, default `1h`, "Chart timeframe"), all translated; domains `discord.com` and `gateway.discord.gg`, all six scopes. `lib.rs` reads it with `include_str!`.
- Produces:

```rust
// message.rs
pub enum Ping<'a> { None, Users(&'a [String]) }
/// The JSON body of a message: embed, buttons, allowed_mentions, and `attachments` when `image`.
pub fn body(card: &Card, ping: Ping<'_>, image: bool) -> Value;
pub const IMAGE_NAME: &str = "chart.png";
// commands.rs
pub fn definitions() -> Value;                              // the body of the bulk overwrite
/// An interaction's `data` → (name, args). `timeframe` goes into a `chart` that names none.
pub fn args(data: &Value, timeframe: &str) -> Option<(String, String)>;
```

Each definition has `type` 1, `contexts` `[0, 1]`, `integration_types` `[0]` and `default_member_permissions` `"0"`. `mark` is left out, since an embed has a colour, as in `Message::discord`.

- [ ] **Step 1: Write the failing tests**

```rust
// message.rs
#[test] fn a_card_is_an_embed() {}              // colour, title, inline fields, description, ISO timestamp, footer "MochiPrep"
#[test] fn an_escaped_card_still_fits() {}      // 20 fields of "*" × 1000, title "_" × 128, note "`" × 2000: every limit
                                                // holds, the sum is ≤ 6000, and no text ends in half an escape
#[test] fn emoji_count_twice() {}               // the limits are in UTF-16 units
#[test] fn only_a_ping_mentions() {}            // card text "@everyone <@1>": parse [] and no users; Ping::Users(["42"]):
                                                // content "<@42>", allowed_mentions {"parse": [], "users": ["42"]}
#[test] fn buttons_keep_their_value() {}        // custom_id == value; 7 buttons make rows of 5 and 2; no buttons: no "components"
#[test] fn an_image_is_shown_in_the_embed() {}  // embed.image.url "attachment://chart.png"
// commands.rs
#[test] fn every_command_is_defined() {}        // the 17 names of the table above, required options first
#[test] fn definitions_fit_discord() {}         // names ^[a-z_]{1,32}$, every description and translation 1..=100 characters
#[test] fn options_are_joined_in_order() {}     // close with side, symbol, account in any order → "My Main BTCUSDT long"
#[test] fn a_chart_gets_the_chosen_timeframe() {}   // "BTC" + account "Main" → "BTC 4h Main"; one that was given stays
#[test] fn an_unknown_option_shape_is_refused() {}  // a nested option or a number value → None
// lib.rs
#[test] fn the_manifest_is_valid() {}           // parses as IntegrationManifest, version == CARGO_PKG_VERSION
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-discord`. Expected: does not compile.
- [ ] **Step 3:** Implement. Escaping goes character by character and stops before the limit, leaving room for "…"; over the 6000 total, the last fields are dropped.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Show cards and commands the way Discord takes them`.

---

### Task 3: The REST client and a fake Discord

**Files:**
- Create: `crates/mochi-integration-discord/src/{rest.rs,fake.rs}` (`fake` behind the feature of that name), `tests/rest.rs`
- Modify: `crates/mochi-plugin-sdk/src/integration.rs` (re-export `mochi_exchange::http::tls_config`)

**Interfaces:**

```rust
pub struct Rest { /* client, base, token: Zeroizing<String> */ }
pub enum Failure { Unauthorized, Refused { status: u16, code: u64 }, Unknown }   // no Discord text inside
impl Rest {
    pub fn new(base: Base, token: Zeroizing<String>) -> Result<Rest, Failure>;   // a token no header can hold → Unauthorized
    pub async fn application_id(&self) -> Result<String, Failure>;               // GET /applications/@me
    pub async fn in_a_server(&self) -> Result<bool, Failure>;                    // GET /users/@me/guilds?limit=1
    pub async fn set_commands(&self, app: &str, all: &Value) -> Result<(), Failure>;
    pub async fn channel(&self, id: &str) -> Result<Channel, Failure>;           // Channel { name, guild: Option<String> }
    pub async fn open_dm(&self, user: &str) -> Result<Dm, Failure>;              // Dm { channel, name }
    pub async fn send(&self, channel: &str, body: &Value) -> Result<(), Failure>;
    // These four are authorised by the interaction's token, not the bot's.
    pub async fn acknowledge(&self, id: &str, token: &str, body: &Value) -> Result<(), Failure>;
    pub async fn edit_answer(&self, app: &str, token: &str, body: &Value, png: Option<Vec<u8>>) -> Result<(), Failure>;
    pub async fn delete_answer(&self, app: &str, token: &str) -> Result<(), Failure>;
    pub async fn follow_up(&self, app: &str, token: &str, body: &Value) -> Result<(), Failure>;
}
impl From<Failure> for IntegrationError   // fixed texts; 50007: "This person does not accept messages from the bot"
```

Each call has a 10 second limit, `acknowledge` 2.5 seconds. `fake::FakeDiscord` serves REST and the gateway on loopback, records every request, and can be told: refuse the token, answer a route with a status, hold a reply until released, send a gateway message, close with a code, drop the socket.

- [ ] **Step 1: Write the failing tests** (`tests/rest.rs`)

```rust
#[tokio::test] async fn a_message_is_posted_once() {}         // path, Authorization "Bot …", User-Agent, body
#[tokio::test] async fn a_short_rate_limit_is_waited_out() {} // 429 with a small retry_after, then 200 → two requests, Ok
#[tokio::test] async fn a_long_rate_limit_is_refused() {}     // retry_after 60 → one request, Refused { status: 429, .. }
#[tokio::test] async fn an_unknown_outcome_is_not_sent_again() {}  // 502, a held reply, a dropped socket → one request each, Unknown
#[tokio::test] async fn an_image_goes_with_its_message() {}   // multipart: payload_json and files[0], image/png, the same bytes
#[tokio::test] async fn a_redirect_is_not_followed() {}       // 302 to a second listener: it sees no request
#[test]        fn a_failure_never_names_the_token() {}        // Debug and text of every Failure and IntegrationError
#[test]        fn only_discord_gets_the_token() {}            // http://, discord.com.evil.example, a user@host → refused
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-discord --features fake`. Expected: does not compile.
- [ ] **Step 3:** Implement. `multipart` is a `reqwest` feature asked for by this crate only. The time limits are fields of `Rest`, so a test of a held reply sets a short one.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Talk to Discord's REST API, and test it against a fake`.

---

### Task 4: The gateway

**Files:**
- Create: `crates/mochi-integration-discord/src/gateway.rs`, `tests/gateway.rs`

**Interfaces:**

```rust
pub enum Signal { Ready, Lost, Refused(&'static str), Interaction(Value) }
/// Keeps the connection until dropped. Ends by itself only after `Refused`.
pub async fn run(address: GatewayAddress, token: Zeroizing<String>, out: mpsc::Sender<Signal>);
```

Behaviour the tests do not fix by themselves:
- Hello: first heartbeat after `heartbeat_interval` × a random 0..1, then every interval; op 1 from Discord is answered at once. A heartbeat not acknowledged by the next one closes the socket with 4000 and resumes.
- Resume with `session_id`, `seq` and `resume_gateway_url` after op 7, op 9 `true`, a lost socket, and close codes other than those below. Identify again after op 9 `false` (waiting a random 1 to 5 seconds), 4007 and 4009.
- 4004, 4010, 4011, 4012, 4013 and 4014 are final: `Refused`. The text for 4004 is "Discord does not accept this bot token".
- Backoff is the SDK's `feed::backoff`, reset after 60 healthy seconds, under the identify limit in Global Constraints.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn it_identifies_and_reports_ready() {}     // intents 0, properties, token
#[tokio::test] async fn it_beats_and_answers_a_request_to_beat() {}
#[tokio::test] async fn a_silent_connection_is_replaced() {}     // no ACK → a new socket with op 6 and the last seq
#[tokio::test] async fn a_lost_connection_resumes() {}           // at resume_gateway_url, after Signal::Lost, then Ready
#[tokio::test] async fn an_invalid_session_identifies_again() {} // op 9 false → op 2, not op 6
#[tokio::test] async fn a_refused_token_stops_and_says_so() {}   // close 4004 → Refused, and no second connection
#[test]        fn a_resume_address_elsewhere_is_ignored() {}     // wss://evil.example, ws://, discord.gg.evil.example → the usual address
#[test]        fn identifies_stay_under_the_daily_limit() {}     // 24 h of connections that drop at once: < 1000
#[tokio::test] async fn an_unreadable_message_is_skipped() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-discord --features fake --test gateway`. Expected: does not compile.
- [ ] **Step 3:** Implement, with the timing in a pure `Pace`, so the daily limit is tested without waiting. The fake's Hello names a short heartbeat interval.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Keep a gateway connection to Discord`.

---

### Task 5: Settings, destinations and notifications

**Files:**
- Create: `crates/mochi-integration-discord/src/{plugin.rs,main.rs}`, `tests/serve.rs`

**Interfaces:**
- Produces `pub struct Discord` implementing `Integration`, with `Discord::new(Options)`; `main.rs` runs it on one thread (`current_thread`), like the exchange plugins. `Options` holds the addresses, the time limits and the 60 second check, so tests can shorten them.
- Destinations: `dm:<user id>` for each allowed user ("<name> (private)", `private: true`) and `<channel id>` for each allowed channel ("#<name>"), all offering `on` and `ping`.

On `configure`, the plugin answers at once, then works in its own task: check the token (`application_id`), set the commands, open the gateway, look up the places, report `connected`. The same token again keeps the connection and only looks up the places, then reports `connected` again so the core asks for destinations. A failed `set_commands` does not stop notifications: the status says "Commands could not be set up", and it is tried again on the 60 second check. `destinations` answers from what was looked up, so reporting never loops.

A channel without a `guild_id`, or one Discord answers 403 or 404 for, is left out and named in the status. A lookup that fails otherwise keeps the place, named by its id.

`deliver`: `on` to a person sets flag 4096 (silent), `ping` to a person sets no flag, `on` to a channel mentions no one, `ping` to a channel mentions `users`. A destination that is not allowed now is `Invalid`.

- [ ] **Step 1: Write the failing tests** (through `IntegrationPipe` and `FakeDiscord`)

```rust
#[tokio::test] async fn it_connects_and_lists_its_places() {}
#[tokio::test] async fn a_private_message_is_silent_unless_it_pings() {}   // flags 4096, then none
#[tokio::test] async fn a_channel_ping_mentions_the_given_users() {}
#[tokio::test] async fn a_place_that_is_not_allowed_gets_nothing() {}      // Invalid, and no request
#[tokio::test] async fn a_wrong_token_is_refused_and_a_new_one_works() {}  // 401 → refused; configure → connected, same process
#[tokio::test] async fn a_new_access_list_keeps_the_connection() {}        // one identify; `connected` twice; new destinations
#[tokio::test] async fn another_token_replaces_the_connection() {}         // the old socket closes; nothing more uses the old token
#[tokio::test] async fn a_bot_in_no_server_shows_its_invite_link() {}
    // reason has https://discord.com/oauth2/authorize?client_id=…&scope=bot+applications.commands&permissions=52224;
    // once the fake has a server, the next check reports `connected` without a reason
#[tokio::test] async fn a_channel_it_cannot_see_is_named() {}
#[tokio::test] async fn commands_that_cannot_be_set_up_do_not_stop_notifications() {}
#[tokio::test] async fn it_writes_no_secret() {}                // stdout and every status, after failures of each kind
#[test]        fn the_program_ends_when_its_input_does() {}     // the real binary: exits 0, nothing on stderr
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-discord --features fake --test serve`. Expected: does not compile.
- [ ] **Step 3:** Implement. 52224 is View Channel, Send Messages, Embed Links and Attach Files.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Post notifications to Discord`.

---

### Task 6: Commands and answers

**Files:**
- Create: `crates/mochi-integration-discord/src/interactions.rs`, `tests/commands.rs`
- Modify: `src/plugin.rs`

**Interfaces:**

```rust
pub enum Asked { Command { name: String, args: String }, Press { value: String } }
pub struct Interaction { pub id: String, pub token: Zeroizing<String>, pub origin: Origin, pub asked: Asked, pub locale: String }
pub fn read(raw: &Value) -> Option<Interaction>;
/// The interactions waiting for an answer: each for 14 minutes, at most 1000, the oldest given up first.
pub struct Open { /* id → token */ }
```

- `origin.user` is `member.user.id` in a server and `user.id` in a private chat. `private` is true only when `context` is 1 and there is no `guild_id`. `sent_at_ms` is `(id >> 22) + 1420070400000`, never the plugin's clock.
- Listed user in a private chat or an allowed channel: acknowledge with type 5, and once Discord accepted, put it in `Open` and send the `command` or `press` event. On any failure, nothing is sent. With `private_answers` on, the acknowledgement in a channel carries flag 64, so only that person sees the answer.
- Anyone else: type 4 with flag 64 (ephemeral) and "Not available" in the reader's locale (en, zh-TW, zh-CN, ja). A listed user in another channel: "This channel is not on MochiPrep's list. Its id is <id>."
- `respond`: a card edits the placeholder, with its image and buttons. `Denied` (the owner removed them meanwhile) deletes the placeholder and sends the ephemeral text. An interaction not in `Open` is `Invalid`. One given up after 14 minutes has its placeholder deleted.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn a_command_is_acknowledged_then_relayed() {}  // order of the two; the exact Origin, name and args
#[tokio::test] async fn a_command_discord_no_longer_waits_for_is_not_relayed() {}  // 404 code 10062, and a timeout → no event
#[tokio::test] async fn a_stranger_gets_nothing_but_not_available() {}   // ephemeral, no event; translated for zh-TW
#[tokio::test] async fn a_listed_user_elsewhere_is_told_the_channel_id() {}
#[tokio::test] async fn a_private_chat_needs_no_channel() {}
#[tokio::test] async fn a_press_keeps_its_card() {}                  // type 5, value unchanged, the pressed message not edited
#[tokio::test] async fn an_answer_replaces_the_placeholder() {}      // with image and buttons; a second respond is Invalid
#[tokio::test] async fn private_answers_are_ephemeral_in_channels() {}   // flag 64 there, none in a private chat, none when off
#[tokio::test] async fn an_answer_mentions_no_one() {}               // allowed_mentions parse []
#[tokio::test] async fn a_new_access_list_keeps_open_answers() {}    // configure between the command and its respond
#[tokio::test] async fn a_late_denial_shows_nothing_in_public() {}
#[tokio::test] async fn an_unanswered_command_is_cleaned_up() {}     // past the limit in Options → DELETE
#[tokio::test] async fn a_slow_acknowledgement_delays_no_other() {}  // one held reply, a second command still relayed
#[test]        fn an_odd_interaction_is_not_read() {}                // no user, a modal, a ping, an id that is no number
```

- [ ] **Step 2:** Run `cargo test -p mochi-integration-discord --features fake --test commands`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-integration-discord --features fake`. Expected: pass.
- [ ] **Step 5:** Commit: `Take commands and button presses from Discord`.

---

### Task 7: The official catalog of integrations

**Files:**
- Modify: `scripts/plugins-catalog.mjs` and its test, `.github/workflows/{build,release}.yml`, `crates/mochi-server/src/runtime/{catalog.rs,mod.rs}`, `runtime/integrations/{mod,manage}.rs`, `routes/integrations.rs`, `src/main.rs`
- Test: `crates/mochi-server/tests/integration_catalog.rs`

**Interfaces:**
- `plugins-catalog.mjs --kind exchange|integration` (default `exchange`, output unchanged). `INTEGRATION_IDS = ['discord']`; a package whose signed manifest is not of that kind is an error.
- `Catalog::integrations()` reads `releases/latest/download/integrations.json`; `Catalog` methods take any `InstallerOf<M>`; `RuntimeOptions.integration_catalog: Option<Catalog>`, `None` offline.
- `GET /api/integrations` gains `catalog: { available: [{ id, name, version }], error? }`, filtered by this computer's target and `INTEGRATION_PROTOCOL_VERSION`.
- `POST /api/integrations/install { id }` → the same `IntegrationUpload` as an upload. The package must be signed by the official key and hold integration `id`. Two installs of one id at once: the second is a 409.
- Build workflow: builds, packs, signs and uploads `discord-<triple>.mochiplugin` from `crates/mochi-integration-discord` next to the exchange plugins. Release workflow: the job that writes `plugins.json` also writes, signs and uploads `integrations.json` and its `.minisig`.

- [ ] **Step 1: Write the failing tests**

```js
// plugins-catalog.test.mjs
test('the integration catalog lists discord only, and the exchange catalog never does')
test('a package of the other kind is refused')
test('an incomplete set of targets is refused')   // for --kind integration
```
```rust
// integration_catalog.rs
#[tokio::test] async fn the_list_offers_official_integrations() {}
#[tokio::test] async fn an_install_waits_for_approval_then_runs() {}   // Pending, official, six scopes; nothing on disk before approval
#[tokio::test] async fn an_update_with_the_same_scopes_needs_no_approval() {}
#[tokio::test] async fn a_package_not_signed_by_mochiprep_is_refused() {}
#[tokio::test] async fn a_package_holding_another_plugin_is_refused() {}   // another id, and an exchange package
#[tokio::test] async fn offline_there_is_no_catalog() {}
#[tokio::test] async fn a_failed_catalog_still_lists_what_is_installed() {}
```

- [ ] **Step 2:** Run `node --test scripts/plugins-catalog.test.mjs` and `cargo test -p mochi-server --test integration_catalog`. Expected: FAIL.
- [ ] **Step 3:** Implement. `upload_integration` and the install share one function that checks and holds the package.
- [ ] **Step 4:** Run both again, plus `cargo test -p mochi-server --test plugin_catalog` and `node --test "scripts/*.test.mjs"`. Expected: pass.
- [ ] **Step 5:** Commit: `Offer official integrations from a signed catalog`.

---

### Task 8: Settings and the owner's guide

**Files:**
- Modify: `packages/shared` (the `IntegrationList` type), `apps/web/src/components/{IntegrationsCard,IntegrationPage}.tsx`, `apps/web/test/{integrations-card,integration-page}.test.tsx`, `apps/web/src/locales/*.json`
- Create: `docs/DISCORD.md`

**What the page gains:**
- A row per offered integration that is not installed, with **Install**; **Update** on an installed official one when the catalog has another version, as `ExchangesCard` does. Both open the existing approval dialog when the answer is pending. A catalog error is shown as it is there.
- On the official Discord plugin's page, MochiPrep's own help at **People**: "In Discord turn on Developer Mode, then right-click your name > Copy User ID", and a link to the guide. Where the token is comes from the plugin's manifest.
- An `https://discord.com/oauth2/authorize?` address in a connection reason is a link that opens in a new tab (`rel="noreferrer"`); any other text stays text.

`docs/DISCORD.md` (for the owner, not developers): create the application and bot, copy the token, install and approve the plugin, invite the bot, add yourself and a channel, choose notifications, the commands, what others in the channel see, private answers through a private chat, who can see the commands (`default_member_permissions`, and how a server admin opens them to others), and removing the bot and resetting a leaked token.

- [ ] **Step 1: Write the failing tests** (vitest)

```ts
it('offers an official integration and asks before installing it')
it('offers an update only when the version differs')
it('shows why the catalog could not be read')
it('links the invite address and nothing else in a reason')
it('explains where a Discord user id comes from, only for the official plugin')
```

- [ ] **Step 2:** Run `pnpm test -- integration`. Expected: FAIL.
- [ ] **Step 3:** Implement, with the three translations.
- [ ] **Step 4:** Run `pnpm test` and `pnpm typecheck`. Expected: pass, `catalog.test.ts` included.
- [ ] **Step 5:** Commit: `Install Discord from Settings, with the steps to set it up`.

---

### Task 9: The whole way through, the documents and the PR

**Files:**
- Create: `crates/mochi-server/tests/discord_plugin.rs`
- Modify: `docs/INTEGRATION_PROTOCOL.md` (status, and what a plugin may answer by itself), `AGENTS.md`, `README.md`, `docs/dev/ROADMAP.md`

- [ ] **Step 1: Write the test that joins the real core, the real plugin and the fake Discord**

```rust
#[tokio::test] async fn a_position_is_closed_from_discord() {}        // /close → prompt with two buttons → Confirm → one close, one answer
#[tokio::test] async fn every_discord_command_is_one_the_core_knows() {}  // each definition is relayed and none is answered as unknown;
                                                                      // `help` lists them all
#[tokio::test] async fn a_new_suggestion_can_be_executed_from_discord() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-server --test discord_plugin`. Expected: pass; if not, fix the cause.
- [ ] **Step 3:** Update the documents. Claim only what was run.
- [ ] **Step 4:** Run every check: `cargo fmt --all --check`; `cargo clippy --workspace --exclude mochi-launcher --all-targets -- -D warnings`; `cargo test --workspace --exclude mochi-launcher`; `pnpm test`; `pnpm typecheck`; `node --test "scripts/*.test.mjs"`; `pnpm test:e2e`. Expected: pass.
- [ ] **Step 5:** Build the plugin in release and, with nothing else running, measure its memory while connected to the fake. Expected: at most 20 MiB working set.
- [ ] **Step 6: Live check with the owner.** Start a separate backend with its own data folder and port, never the owner's installed app. The owner creates a test bot and types its token into Settings themselves. Check: connecting with intents 0, `/status` in a private chat, `/chart`, a confirmation on a paper account, a silent and a pinging notification, "Not available" for someone not listed, and that the commands appear. Write down anything not tried in the PR.
- [ ] **Step 7:** CodeRabbit CLI against `dev`; fix valid findings; check the GitHub login; push; open the PR to `dev`. Do not merge.

## After this phase

- The first release with this phase is the first with `integrations.json`. Until it is published, Settings shows that the catalog could not be downloaded; uploading the package by hand works.
- Phase 5 adds the Telegram plugin and its id to `INTEGRATION_IDS`.
