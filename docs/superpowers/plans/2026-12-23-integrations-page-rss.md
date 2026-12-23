# Integrations page and RSS feed: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan
> task by task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** set up the Discord webhook and a new RSS feed in Settings > Integrations, and say who made
each plugin.

**Architecture:** the webhook's form moves from `NotificationsCard` to a page inside
`IntegrationsCard`; the backend's webhook API stays. The feed is a second `ChannelConfig`, so it is
saved, sealed and redacted as the webhook is. The runtime renders the feed and hands it to a listener
of its own through a `watch` channel; the listener has no other way in.

**Tech stack:** React, vitest; Rust, hyper 1 (already under axum), rusqlite; `if-addrs` is new.

**Spec:** `docs/superpowers/specs/2026-12-23-integrations-page-rss-design.md`

## Global constraints

- The main port stays on `127.0.0.1`. The feed's port is 8788 unless changed, IPv4 only.
- Peers answered: `127/8`, `10/8`, `172.16/12`, `192.168/16`, `169.254/16`, `100.64/10`.
- 100 entries kept; at most 32 connections; 10 seconds each; a 128-bit key compared in constant time.
- The key is in no settings answer, log or error; only the links route returns it.
- Text goes through `t`/`msg`, in all four languages. "Official" becomes "By MochiPrep".
- Code, API fields and signing keep the name `official`.

## Review focus

- A webhook's ping ids are saved from a page that stays mounted while the events are changed on
  another: the save must not put old events back. (Task 1)
- `/integrations` fails to load: the webhook's row must still be there. (Task 1)
- An agent or account named `<b>&amp;]]>` or holding a control character: the feed must stay valid and
  show it as typed, less the characters XML forbids, which are left out. (Task 4)
- The feed is turned off and on again at once on the same port: it must open. (Task 5)
- The routing was saved by a newer version with an event this one does not know: the other events must
  survive. (Task 3)

---

## First pull request: the page and the badge

### Task 1: Built-in rows in Integrations, and the webhook's page

**Files:** create `apps/web/src/components/WebhookPage.tsx`; modify `IntegrationsCard.tsx`,
`NotificationsCard.tsx`, `crates/mochi-server/src/runtime/notify.rs` (the sentence naming Settings >
Notifications); test `apps/web/test/webhook-page.test.tsx`, `integrations-card.test.tsx`,
`notifications.test.ts`.

**Interfaces, produced:**

- `BuiltIn { id: string; name: string; state: { text: string; tone: Tone }; page: ReactNode }`, and
  `BuiltInView({ items, open, hidden, onOpen })`. Ids start with `builtin:`, which no plugin id can.
- `WebhookView({ settings, busy, onSave(url), onRemove(), onSavePings(ids) })`, with no requests.
- `savePings(ids)`: reads the settings again, then puts `{ ...fresh.routing, pingDiscord: ids }`.

- [ ] Failing tests: the row shows Built in, and Set up, Not set up or Unreadable; the page has the URL
  field when not set up, and Remove and the ping ids when it is; no field works while locked; the
  Notifications page has no webhook field; saving ids keeps events changed since the page loaded.
- [ ] Implement, with the texts in the three catalogs. `pnpm test`, `pnpm typecheck` pass.
- [ ] Commit.

### Task 2: Who made a plugin

**Files:** modify `ExchangesCard.tsx`, `IntegrationsCard.tsx`, `IntegrationPage.tsx`,
`LauncherControls.tsx`, the catalogs, `README.md`, `docs/EXCHANGES.md`, `docs/DISCORD.md`,
`docs/TELEGRAM.md`, `docs/PLUGIN_PROTOCOL.md`; test `exchanges-card.test.tsx`,
`integrations-card.test.tsx`.

- [ ] Failing tests: an official plugin's badge reads `By MochiPrep` and `Official` appears nowhere;
  `EXCHANGES_DESCRIPTION` names OKX, Bybit and Binance; both cards show `NOT_AFFILIATED`.
- [ ] Implement `NOT_AFFILIATED = msg('MochiPrep is not affiliated with OKX, Bybit, Binance, Discord or
  Telegram.')`, the badge and the notice. Change the guides the same way. Tests pass.
- [ ] Commit, CodeRabbit, all checks, pull request against `dev`.

## Second pull request: the feed

### Task 3: Storing entries and events

**Files:** create `crates/mochi-store/migrations/029_rss_items.sql`, `crates/mochi-store/src/rss.rs`;
modify `runtime/notify_routing.rs`, `runtime/notify.rs`.

**Interfaces, produced:** `add_rss_item(conn, at_ms, title, body, keep)`, `rss_items(conn)` newest
first, `clear_rss_items(conn)`; `NotifyRouting.rss: BTreeSet<NotifyKind>` as top-level names such as
`"agentPaused"`; `NotifyRouting::wants(kind) -> bool` in place of the two `is_off` callers.

- [ ] Failing tests: the 101st entry drops the first and ids go on after a clear; an unknown name in
  `rss` is dropped and the rest stays; a routing saved by v0.3.0 loads with `rss` empty; the public IP
  is not looked up for a feed that is not wanted.
- [ ] Implement, pass, commit.

### Task 4: The feed's text and its listener

**Files:** create `crates/mochi-server/src/rss.rs` (listener), `runtime/rss_feed.rs` (text); modify
`runtime/notify_message.rs` (`Message::entry() -> (String, String)`: the mark and title, then a line
per field and the reason).

**Interfaces, produced:** `render(items) -> String`; `Feed { key, xml }`; `allowed_peer(Ipv4Addr) ->
bool`; `serve(TcpListener, watch::Receiver<Arc<Feed>>)`.

- [ ] Failing tests: `mochi_market`'s reader reads the feed back; markup and control characters stay
  text; the peers in the constraints are allowed and `8.8.8.8`, `172.32.0.1`, `100.128.0.1` are not;
  wrong key, `/`, `/api/state` and `POST` get 404; `HEAD` has no body; a foreign `Host` is answered; 40
  silent connections do not keep a reader out for longer than the time limit.
- [ ] Implement, pass, commit.

### Task 5: Turning it on, off, and a new link

**Files:** modify `runtime/notify.rs`, `runtime/vault.rs`, `runtime/mod.rs` (the API's port in
`RuntimeOptions`), `main.rs`, `routes/notifications.rs`; test `tests/rss.rs`.

**Interfaces, produced:** `PUT /api/settings/notifications/rss {port}`, `DELETE` of it,
`POST .../rss/key`, `GET .../rss/links -> { links: { network: string | null, url: string }[] }`; `NotificationSettings.rss:
{ port: number | null, problem: string | null } | null`.

- [ ] Failing tests: on, read, off; off and on at once; every event on after turning on, and no other
  event changed; a new link stops the old one and keeps the entries; the API's own port and a taken
  port are refused in words; a taken port at start leaves the server running and says so; with a master
  password the port opens only after the unlock; the key is in no settings answer and is redacted from
  a message; Send test adds an entry.
- [ ] Implement, pass, commit.

### Task 6: The feed's page, the RSS column and the guides

**Files:** create `apps/web/src/components/RssPage.tsx`, `docs/RSS.md`; modify `IntegrationsCard.tsx`,
`NotificationsCard.tsx`, the catalogs, `README.md`, `docs/SELF_HOSTING.md`, `AGENTS.md`; test
`rss-page.test.tsx`, `notifications.test.ts`.

- [ ] Failing tests: Turn on with 8788 when off; port, links behind Show, New link, Turn off and both
  warnings when on; the problem when the port is taken; the column only while it is on.
- [ ] Implement. Try it in the browser against a real server, then CodeRabbit, all checks, and a pull
  request against `dev`.
