# Chat plugins, phase 1: notification routing, pings, new events — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let the owner choose, per event and per destination, off / on / on with a ping; add the `signal_new` and `ip_refused` events. Built-in channels only: no plugin is needed.

**Architecture:** A `NotifyRouting` setting replaces `NotifyEvents` as what `Runtime::notify` consults; legacy `notifications.events` is read as the default so current setups send exactly what they send now. Each queued message carries its `Delivery` per destination, and `request_for` shapes the Discord or Telegram body for it. `ip_refused` is recognised in the core from the refusal code a sync or connect already carries, matched against a new optional manifest field `ip_refusal_codes`; the IP comes from the exchange's own text, or an opt-in lookup.

**Tech Stack:** Rust (axum, serde, reqwest, tokio), React + vitest.

**Spec:** `docs/superpowers/specs/2026-12-17-chat-integration-plugins-design.md` (sections "Whitelist and routing settings" and the `ip_refused` / `signal_new` events). Phases 2-5 (integration protocol and host, core command table, Telegram plugin, Discord plugin) get their own plans.

**Deviation from the spec, on purpose:** the spec puts the IP mark on the plugin's rejection. The core already has the exchange's refusal code (`SyncFailure.code`, `refusal_code` in `runtime/exchange_sync.rs`), so the plugin instead declares which codes mean "IP not allowed" in its manifest. No error type changes, so released cores and plugins are unaffected in both directions.

## Global Constraints

- Rust is the release target; every finding is fixed in Rust (memory: rust-is-release-target).
- Discord bodies always keep `"allowed_mentions": {"parse": []}`; a ping adds only `"users": [<ids>]`. Never `@everyone`, never a role.
- Secrets (webhook URL, bot token) never appear in logs, errors, API answers or `{:?}`.
- Reasons in messages are redacted by their caller, as today (`r.redact`).
- Desktop delivery is only `off` or `on`.
- Ping lists: decimal user ids, 1 to 20 digits, at most 10 per platform, no duplicates.
- Setting keys: `notifications.routing` (new), `notifications.events` (legacy, read only).
- Every new user-facing string exists in en, zh-Hant, zh-Hans and ja (`notify_message.rs` `Words`; `apps/web/src/locales/*.json`).
- Before the PR: CodeRabbit CLI against `dev`, fix valid findings (memory: coderabbit-before-pr); `gh auth status` shows `rinnyanneko`; PR targets `dev`.
- Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. An owner with `notifications.events` saved and no routing gets exactly today's messages, to the same channels, with no pings and no new events → test in Task 1 (`legacy_events_map_to_routing`).
2. An agent or account name containing `@everyone` or `<@123>` in a pinged Discord message pings only the listed ids → test in Task 2 (`discord_ping_keeps_parse_empty`).
3. A Telegram chat id that is negative, `-100…` or `@channel` is a group, never "private": no `disable_notification` silencing logic applies → test in Task 2 (`telegram_group_ids_are_not_private`).
4. A suggestion raised during replay sends nothing outside the app → test in Task 4 (`replay_signal_is_not_notified`).
5. A sync that keeps failing with the same IP code sends one `ip_refused`, not one per 5-second sync → test in Task 6 (`ip_refused_once_per_failing_run`).

---

### Task 1: The routing setting

**Files:**
- Create: `crates/mochi-server/src/runtime/notify_routing.rs`
- Modify: `crates/mochi-server/src/runtime/mod.rs` (declare the module)
- Modify: `crates/mochi-server/src/runtime/notify.rs` (add `NotifyKind::SignalNew`, `NotifyKind::IpRefused`; `notify` consults routing)

**Interfaces:**
- Produces (all in `notify_routing.rs`, `pub`):
  - `const NOTIFY_ROUTING_SETTING: &str = "notifications.routing";`
  - `enum Delivery { Off, On, Ping }`, serde lowercase.
  - `struct EventRoute { desktop: Delivery, discord: Delivery, telegram: Delivery }`, serde camelCase, `deny_unknown_fields`.
  - `struct NotifyRouting { agent_paused, sync_lost, reconnect_failed, position_changed, signal_new, ip_refused: EventRoute, ping_discord: Vec<String>, ping_telegram: Vec<String>, lookup_public_ip: bool }`, serde camelCase, `deny_unknown_fields`.
  - `NotifyRouting::from_legacy(events: Option<NotifyEvents>) -> NotifyRouting`
  - `NotifyRouting::route(&self, kind: NotifyKind) -> EventRoute`
  - `NotifyRouting::validate(self, telegram_private: bool) -> Result<NotifyRouting, ApiError>`
  - `Runtime::notify_routing(&self) -> NotifyRouting` and `Runtime::set_notify_routing(&mut self, routing: NotifyRouting) -> Result<(), ApiError>` (in `notify.rs`, next to `notify_events`).

- [ ] **Step 1: Write the failing tests** (unit tests in `notify_routing.rs`)

```rust
#[test]
fn legacy_events_map_to_routing() {
    let legacy = NotifyEvents { agent_paused: true, sync_lost: false, reconnect_failed: true, position_changed: false };
    let r = NotifyRouting::from_legacy(Some(legacy));
    let on = EventRoute { desktop: Delivery::On, discord: Delivery::On, telegram: Delivery::On };
    let off = EventRoute { desktop: Delivery::Off, discord: Delivery::Off, telegram: Delivery::Off };
    assert_eq!(r.agent_paused, on);
    assert_eq!(r.sync_lost, off);
    assert_eq!(r.reconnect_failed, on);
    assert_eq!(r.position_changed, off);
    // Saved legacy settings never start sending events that did not exist then.
    assert_eq!(r.signal_new, off);
    assert_eq!(r.ip_refused, off);
    assert!(r.ping_discord.is_empty() && r.ping_telegram.is_empty() && !r.lookup_public_ip);
}

#[test]
fn nothing_saved_sends_everything_unpinged() {
    let r = NotifyRouting::from_legacy(None);
    for kind in [NotifyKind::AgentPaused, NotifyKind::SyncLost, NotifyKind::ReconnectFailed,
                 NotifyKind::PositionChanged, NotifyKind::SignalNew, NotifyKind::IpRefused] {
        assert_eq!(r.route(kind), EventRoute { desktop: Delivery::On, discord: Delivery::On, telegram: Delivery::On });
    }
}

#[test]
fn validate_refuses_bad_routes() {
    let base = NotifyRouting::from_legacy(None);
    let mut desktop_ping = base.clone(); desktop_ping.sync_lost.desktop = Delivery::Ping;
    assert!(desktop_ping.validate(false).is_err());
    let mut discord_ping_no_ids = base.clone(); discord_ping_no_ids.sync_lost.discord = Delivery::Ping;
    assert!(discord_ping_no_ids.validate(false).is_err());
    let mut tg_group_ping_no_ids = base.clone(); tg_group_ping_no_ids.sync_lost.telegram = Delivery::Ping;
    assert!(tg_group_ping_no_ids.clone().validate(false).is_err());
    // In a private chat a ping is only "with sound": no ids needed.
    assert!(tg_group_ping_no_ids.validate(true).is_ok());
    for bad in ["", "12a", "123456789012345678901", "-5"] {
        let mut r = base.clone(); r.ping_discord = vec![bad.into()];
        assert!(r.validate(false).is_err(), "{bad:?}");
    }
    let mut dup = base.clone(); dup.ping_telegram = vec!["7".into(), "7".into()];
    assert!(dup.validate(false).is_err());
    let mut eleven = base.clone(); eleven.ping_discord = (1..=11).map(|n| n.to_string()).collect();
    assert!(eleven.validate(false).is_err());
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p mochi-server --lib notify_routing`
Expected: compile errors (module and types do not exist).

- [ ] **Step 3: Implement the module, the two `NotifyKind` variants, and `Runtime::notify_routing` / `set_notify_routing`**

`notify_routing()` reads `NOTIFY_ROUTING_SETTING`; when absent or unreadable it returns `from_legacy(<the stored NotifyEvents, if any>)`. `set_notify_routing` calls `validate(<the saved Telegram chat is private>)` before `set_setting`. A Telegram chat id is private only when it parses as an `i64` greater than 0. `Runtime::notify` asks `self.notify_routing().route(kind)` instead of `notify_events().wants(kind)`, and returns early when all three deliveries are `Off`. Task 2 changes what `queue` receives; until then pass the route through and keep today's sending for anything not `Off`.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p mochi-server --lib notify`
Expected: PASS, the existing notify tests included.

- [ ] **Step 5: Commit**

```bash
git add crates/mochi-server/src/runtime/notify_routing.rs crates/mochi-server/src/runtime/mod.rs crates/mochi-server/src/runtime/notify.rs
git commit -m "Add per-destination notification routing, read from the old event switches by default"
```

---

### Task 2: Deliveries: pings and silent sends

**Files:**
- Modify: `crates/mochi-server/src/runtime/notify.rs` (`Outgoing`, `Notifier::queue`, `request_for`, `deliver`, the `test` route's call)
- Modify: `crates/mochi-server/src/routes/notifications.rs` (test message uses `Delivery::On`)

**Interfaces:**
- Consumes: `Delivery`, `EventRoute`, `NotifyRouting` from Task 1.
- Produces:
  - `struct Outgoing { channel: ChannelConfig, message: Message, delivery: Delivery, pings: Vec<String> }`
  - `fn Notifier::queue(&mut self, message: Message, route: EventRoute, routing: &NotifyRouting)`
  - `fn request_for(channel: &ChannelConfig, message: &Message, delivery: Delivery, pings: &[String]) -> (String, serde_json::Value)`
  - `pub async fn deliver(client, channel, message, delivery: Delivery, pings: &[String]) -> Result<(), String>`
  - `fn telegram_private(chat_id: &str) -> bool`

- [ ] **Step 1: Write the failing tests** (in `notify.rs` tests)

```rust
#[test]
fn discord_ping_keeps_parse_empty() {
    let ch = ChannelConfig::Discord { url: "https://discord.com/api/webhooks/1/abc".into() };
    let msg = Message::agent_paused(&Wording::default(), "@everyone <@999>", "x", 0);
    let (_, body) = request_for(&ch, &msg, Delivery::Ping, &["111".into(), "222".into()]);
    assert_eq!(body["content"], "<@111> <@222>");
    assert_eq!(body["allowed_mentions"], serde_json::json!({ "parse": [], "users": ["111", "222"] }));
    let (_, plain) = request_for(&ch, &msg, Delivery::On, &["111".into()]);
    assert!(plain.get("content").is_none());
    assert_eq!(plain["allowed_mentions"], serde_json::json!({ "parse": [] }));
}

#[test]
fn telegram_private_chat_on_is_silent_and_ping_rings() {
    let ch = ChannelConfig::Telegram { token: TOKEN.into(), chat_id: "123456".into() };
    let msg = Message::test(&Wording::default(), 0);
    let (_, on) = request_for(&ch, &msg, Delivery::On, &[]);
    assert_eq!(on["disable_notification"], true);
    let (_, ping) = request_for(&ch, &msg, Delivery::Ping, &[]);
    assert_eq!(ping["disable_notification"], false);
}

#[test]
fn telegram_group_ping_mentions_by_id() {
    let ch = ChannelConfig::Telegram { token: TOKEN.into(), chat_id: "-1001234".into() };
    let msg = Message::test(&Wording::default(), 0);
    let (_, ping) = request_for(&ch, &msg, Delivery::Ping, &["42".into()]);
    assert!(ping["text"].as_str().unwrap().starts_with("<a href=\"tg://user?id=42\">🔔</a>"));
    let (_, on) = request_for(&ch, &msg, Delivery::On, &["42".into()]);
    assert!(!on["text"].as_str().unwrap().contains("tg://user"));
    assert!(on.get("disable_notification").is_none());
}

#[test]
fn telegram_group_ids_are_not_private() {
    for id in ["-5", "-1001234", "@my_channel", "0"] { assert!(!telegram_private(id), "{id}"); }
    assert!(telegram_private("123456"));
}
```

(`TOKEN` is the valid-shaped token the existing tests already use.)

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p mochi-server --lib notify::tests`
Expected: compile errors on the new `request_for` arity.

- [ ] **Step 3: Implement**

`queue` keeps the desktop note only when `route.desktop == Delivery::On`; for each configured channel whose delivery is not `Off`, it queues an `Outgoing` with that delivery and that platform's ping list. Discord ping: `content` is the ids as `<@id>` joined by one space, `allowed_mentions.users` the same ids. Telegram: in a private chat set `disable_notification` to `delivery == On`; in a group, a ping prefixes the text with one `<a href="tg://user?id=ID">🔔</a>` per id, joined by a space, then a newline. The test route sends with `Delivery::On` and no pings. The `TestSink` records only messages actually queued (not `Off`), keeping its `(channel, text)` shape so existing integration tests stand.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p mochi-server --lib notify && cargo test -p mochi-server --test okx_runtime notif`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/mochi-server/src/runtime/notify.rs crates/mochi-server/src/routes/notifications.rs
git commit -m "Ping chosen users on Discord and Telegram, and send quietly in a private Telegram chat"
```

---

### Task 3: Routing API and the settings card

**Files:**
- Modify: `crates/mochi-server/src/runtime/notify.rs` (`NotificationSettings`: replace `events` with `routing: NotifyRouting`, add `telegram_private: bool`)
- Modify: `crates/mochi-server/src/routes/notifications.rs` (add `PUT /api/settings/notifications/routing`; remove `PUT /api/settings/notifications/events`)
- Modify: `crates/mochi-server/tests/okx_runtime.rs` (the tests at the `/events` calls, ~lines 4040-4110, move to `/routing`)
- Modify: `apps/web/src/components/NotificationsCard.tsx`, `apps/web/test/notifications.test.ts`, `apps/web/src/locales/{ja,zh-Hans,zh-Hant}.json`

**Interfaces:**
- Consumes: `Runtime::notify_routing`, `set_notify_routing` (Task 1).
- Produces: `PUT /api/settings/notifications/routing`, body `NotifyRouting` JSON (camelCase), answer `NotificationSettings`; malformed body → 400 `"Choose where each event goes"`; validation errors as `validate` words them. TS types `Delivery = 'off' | 'on' | 'ping'`, `EventRoute`, `NotifyRouting` in `NotificationsCard.tsx`.

- [ ] **Step 1: Write the failing server test** (in `okx_runtime.rs`, replacing the `/events` ones)

```rust
// PUT routing with sync_lost.discord = "ping" and pingDiscord ["111"] → 200, GET shows it.
// The same with pingDiscord [] → 400, and GET still shows the previous routing.
// PUT /api/settings/notifications/events → 404.
// With a Discord channel saved and routing sync_lost.discord = "off", a lost sync puts nothing for discord in the test sink.
```

Write these four as one test function `notification_routing_api`, using the harness calls the replaced tests used.

- [ ] **Step 2: Write the failing web test** (`apps/web/test/notifications.test.ts`)

```ts
it('saves a ping for one event and one destination', async () => {
  // render the card with a settings answer: discord true, telegram true, telegramPrivate false,
  // routing all 'on', pingDiscord ['111']
  // choose "ping" in the Discord cell of the "lost sync" row
  // expect PUT /settings/notifications/routing with routing.syncLost.discord === 'ping'
});
it('offers only off and on for the desktop column', ...);
it('shows a destination column only for a configured channel', ...);
```

- [ ] **Step 3: Run both to see them fail**

Run: `cargo test -p mochi-server --test okx_runtime notification_routing_api` and `pnpm test -- notifications`
Expected: FAIL (route missing; card still has checkboxes).

- [ ] **Step 4: Implement**

Server: the route and the settings field. Web: the event checkboxes become a table, one row per event (the existing four labels plus "A new suggestion is waiting" and "An exchange refused the key's IP address"), one column for Desktop and one per configured channel; each cell a three-way select (two-way for Desktop). Below it, a "Ping these Discord user ids" and a "Ping these Telegram user ids" field (comma separated), shown when that channel is configured, and a switch "When the exchange does not say which IP it refused, look it up (asks api.ipify.org)". Save on change as the checkboxes do today, reverting on error the same way. Add every new string to the three locale files.

- [ ] **Step 5: Run the checks**

Run: `cargo test -p mochi-server --test okx_runtime notif && pnpm test && pnpm typecheck`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/mochi-server apps/web
git commit -m "Choose per event where notifications go and whom they ping"
```

---

### Task 4: `signal_new`

**Files:**
- Modify: `crates/mochi-server/src/runtime/notify_message.rs` (`Words`: `signal_new`, `symbol`, `action`, `expires`; `Message::signal_new`)
- Modify: `crates/mochi-server/src/runtime/agent_cycle.rs` (the loop over `owned` records with outcome `SIGNAL`, ~line 1077, where the suggestion toast is emitted)
- Test: `crates/mochi-server/tests/okx_runtime.rs` or the agent test file that already drives a SIGNAL-mode agent (find with `grep -ln '"SIGNAL"' crates/mochi-server/tests`)

**Interfaces:**
- Produces: `pub(super) fn Message::signal_new(words: &Wording, agent: &str, symbol: &str, action: &str, expires_at: Option<i64>, at: i64) -> Message` — colour BLUE, mark `💡`, title `words.signal_new` ("New suggestion" / 「新建議」 / 「新建议」 / 「新しい提案」), fields agent, symbol, action, and "expires" as `iso_string` when present.

- [ ] **Step 1: Write the failing tests**

```rust
// live_signal_is_notified: a SIGNAL-mode agent on live data produces a suggestion →
//   the test sink holds one message whose plain text contains the agent name and the symbol.
// replay_signal_is_not_notified: the same agent on replay → the sink holds nothing for it
//   (the in-app toast still appears).
```

- [ ] **Step 2: Run to see them fail**

Run: `cargo test -p mochi-server --test <that file> signal_is`
Expected: FAIL (nothing in the sink).

- [ ] **Step 3: Implement**

In the loop that emits the suggestion toast, when `source != DataSource::Replay`, call `self.notify(NotifyKind::SignalNew, |words, at| Message::signal_new(words, &a.name, symbol, action, record["signalExpiresAt"].as_i64(), at))`. Agent names are owner-typed and already safe in cards (Discord escaping via `plain_markdown`, Telegram HTML escaping).

- [ ] **Step 4: Run the tests**

Run: `cargo test -p mochi-server --test <that file> signal_is && cargo test -p mochi-server --lib notify_message`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git commit -am "Notify when an agent suggests a trade"
```

---

### Task 5: Which refusals mean "IP not allowed"

**Files:**
- Modify: `crates/mochi-plugin-protocol/src/manifest.rs` (`Manifest.ip_refusal_codes`)
- Modify: `docs/plugin-protocol.schema.json` (regenerated), `docs/PLUGIN_PROTOCOL.md` (one bullet in the optional-fields list)
- Modify: `crates/mochi-exchange-okx/manifest.json` (`["50110"]`), `crates/mochi-exchange-bybit/manifest.json` (`["10010"]`), `crates/mochi-exchange-binance/manifest.json` (`["-2015"]`)
- Create: `crates/mochi-server/src/runtime/ip_refusal.rs` (declared in `runtime/mod.rs`)

**Interfaces:**
- Produces:
  - `Manifest.ip_refusal_codes: Vec<String>` with `#[serde(default, skip_serializing_if = "Vec::is_empty")]`, doc comment: exchange refusal codes meaning the caller's IP is not on the key's allowlist.
  - `pub(super) fn ip_in_text(text: &str) -> Option<std::net::IpAddr>`
  - `pub(super) struct IpRefusal { pub ip: Option<IpAddr> }`
  - `pub(super) fn Runtime::ip_refusal(&self, exchange: &ExchangeId, code: Option<&str>, text: &str) -> Option<IpRefusal>` — `Some` only when the exchange's plugin manifest (`self.plugins.venue(exchange)`) lists `code`.

- [ ] **Step 1: Write the failing tests**

```rust
// mochi-plugin-protocol tests/wire.rs
#[test]
fn manifest_ip_refusal_codes_are_optional() {
    // the OKX manifest JSON without the field parses, with an empty list,
    // and serialises back without the field; with ["50110"] it round-trips.
}

// ip_refusal.rs unit tests
#[test]
fn ip_is_taken_from_the_exchange_text() {
    assert_eq!(ip_in_text("Invalid API-key, IP, or permissions for action, request ip: 203.0.113.7"),
               Some("203.0.113.7".parse().unwrap()));
    assert_eq!(ip_in_text("Your IP 198.51.100.4 is not included in your API key's IP whitelist."),
               Some("198.51.100.4".parse().unwrap()));
    assert_eq!(ip_in_text("request ip: 2001:db8::1"), Some("2001:db8::1".parse().unwrap()));
    assert_eq!(ip_in_text("Unmatched IP, please check your API key's bound IP addresses."), None);
    assert_eq!(ip_in_text("code 50110 at 12:30"), None);
    assert_eq!(ip_in_text("request ip: 0.0.0.0"), None);
}
```

- [ ] **Step 2: Run to see them fail**

Run: `cargo test -p mochi-plugin-protocol && cargo test -p mochi-server --lib ip_refusal`
Expected: FAIL / compile errors.

- [ ] **Step 3: Implement**

`ip_in_text` splits on every character that is not an ASCII hex digit, `.` or `:`, trims trailing `.` and `:` from each piece, and returns the first piece that parses as `IpAddr` and is not unspecified. Confirm `Manifest` has no `deny_unknown_fields` (it has none today), so released cores ignore the new field. Regenerate the schema with `MOCHI_UPDATE_SCHEMA=1 cargo test -p mochi-plugin-protocol`. In `PLUGIN_PROTOCOL.md` add: "`ip_refusal_codes` (default empty): the exchange's refusal codes that mean the caller's IP is not on the key's allowlist. The core then tells the owner, with the IP when the refusal text contains one."

- [ ] **Step 4: Run the tests**

Run: `cargo test -p mochi-plugin-protocol && cargo test -p mochi-server --lib ip_refusal`
Expected: PASS, including the schema freshness test.

- [ ] **Step 5: Commit**

```bash
git commit -am "Let an exchange plugin say which refusals mean its key's IP is not allowed"
```

---

### Task 6: `ip_refused` on syncs and reconnects

**Files:**
- Modify: `crates/mochi-server/src/runtime/exchange_sync.rs` (`record_sync` returns whether this failure starts a run or changes its code; the caller and the reconnect failure block notify)
- Modify: `crates/mochi-server/src/error.rs` (`ApiError.refusal_code: Option<String>`, `with_refusal_code`, `refusal_code()`)
- Modify: `crates/mochi-server/src/runtime/exchange.rs` (`refused_for` sets the refusal code)
- Modify: `crates/mochi-server/src/runtime/notify_message.rs` (`Message::ip_refused`, words `ip_refused`, `ip`, `ip_hint`, `ip_hint_binance`)
- Modify: `crates/mochi-server/src/runtime/ip_refusal.rs` (`lookup_public_ip`)
- Test: `crates/mochi-server/tests/binance.rs` (fake Binance can answer `-2015` with a request ip text) and `crates/mochi-server/tests/bybit.rs` (`10010`)

**Interfaces:**
- Consumes: `Runtime::ip_refusal`, `ip_in_text` (Task 5); `NotifyKind::IpRefused` (Task 1); `notify_routing().lookup_public_ip`.
- Produces:
  - `fn record_sync(...) -> (Option<String>, bool)`: the lost text as today, and `true` when this failure starts a failing run or changes its `kind` or `code` (the same test that decides to log a note today).
  - `pub(super) fn Message::ip_refused(words: &Wording, account: &str, exchange: &str, ip: Option<&str>, binance: bool, at: i64) -> Message` — colour RED, mark `🚫`, title "{exchange} refused the key's IP address", fields account, exchange, IP (when known), note "Add this IP to the API key's IP allowlist on {exchange}, then reconnect." plus, for Binance, "This code also covers a wrong key or a missing permission."
  - `pub(super) async fn lookup_public_ip(client: &reqwest::Client) -> Option<IpAddr>`: `GET https://api.ipify.org` with the notifier's client (no proxy, no redirects, 10 s timeout), body trimmed and parsed as `IpAddr`, at most 64 bytes read.

- [ ] **Step 1: Write the failing tests**

```rust
// ip_refused_once_per_failing_run (bybit.rs): connect, then make every fake Bybit private read
//   answer retCode 10010; run several syncs → the sink holds exactly one ip_refused message,
//   without an IP; sync healthy again, then 10010 again → a second one.
// ip_refused_names_the_ip (binance.rs): sync answers -2015 with
//   "Invalid API-key, IP, or permissions for action, request ip: 203.0.113.7" →
//   the message's plain text contains "203.0.113.7" and the Binance caveat.
// ip_refused_on_reconnect (binance.rs, with a master password): saved key, restart, unlock while
//   the fake answers -2015 → one ip_refused and the existing reconnect_failed both arrive.
// other_refusals_are_not_ip (bybit.rs): a refusal with another code → no ip_refused.
```

- [ ] **Step 2: Run to see them fail**

Run: `cargo test -p mochi-server --test bybit ip_refused && cargo test -p mochi-server --test binance ip_refused`
Expected: FAIL.

- [ ] **Step 3: Implement**

In `after_sync`, when `record_sync` reports a new cause and the failure's code matches `ip_refusal`, notify `IpRefused` at once (not after the grace period: the owner needs to fix the allowlist either way). On the reconnect failure path, use `error.refusal_code()` and `error.message()` the same way, beside the existing `ReconnectFailed`. When the refusal has no IP and `lookup_public_ip` is on, spawn `lookup_public_ip` and notify from its completion through the runtime handle, as other asynchronous completions reach the actor; a failed lookup sends the message without an IP. The IP text passes through `r.redact` like every reason. Add the four phrases to `Words` in all four languages.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p mochi-server`
Expected: PASS, the whole crate.

- [ ] **Step 5: Commit**

```bash
git commit -am "Tell the owner when an exchange refuses the key's IP address, and which IP"
```

---

### Task 7: Docs, full verification, review, PR

**Files:**
- Modify: `README.md` (notifications section: routing, pings, the two new events, the IP lookup and which service it asks)
- Modify: `docs/superpowers/specs/2026-12-17-chat-integration-plugins-design.md` (one line under `ip_refused` pointing to the manifest-field approach this plan took)

- [ ] **Step 1: Write the docs changes.**
- [ ] **Step 2: Run everything**

Run: `cargo test --workspace --exclude mochi-launcher && pnpm test && pnpm typecheck && cargo clippy --workspace --all-targets -- -D warnings`
Expected: all pass, no warnings.

- [ ] **Step 3: CodeRabbit** — `coderabbit review --agent --base dev`; verify each finding against the code, fix the valid ones, re-run step 2.
- [ ] **Step 4: Commit and push** — `gh auth status` shows `rinnyanneko`; `git push -u origin claude/chat-plugins-design`.
- [ ] **Step 5: Open a ready-for-review PR against `dev`** titled "Notification routing, pings, suggestion and IP-refusal alerts (chat plugins phase 1)", body ending with the Claude Code line. Do not merge.
