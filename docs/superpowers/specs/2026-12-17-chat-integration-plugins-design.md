# Chat integration plugins (Telegram and Discord)

**Status:** draft for the owner's approval, 2026-12-17.

## Why

The owner is usually away from home and reaches MochiPrep by RDP into the home PC. RDP is slow
for what they do most: glance at PnL and agent performance, look at a chart, tell an agent
something. Today's outside notifications (`runtime/notify.rs`) are one way: a Discord webhook and
a Telegram bot token post cards to one place each, Discord with every mention turned off, so the
owner cannot be pinged or messaged privately. When the home IP changes, an IP-bound OKX key stops
working and nothing says why.

The owner wants to read status, change a few settings and give commands from Telegram and Discord
(both), limited to a whitelist, and wants this to be a plugin, with the protocol designed so the
community can write such plugins later.

## Goals

1. Read from chat: account equity and PnL, positions, agent status and track record, recent
   decisions, a candle chart.
2. Act from chat: the commands in [Commands](#commands), each in a tier that decides how much
   protection it gets.
3. Message an agent from chat, through the existing `message_agent` path.
4. Per-event notification routing chosen by the owner: for each event, which destinations get it
   and whether each pings them (Discord mention, Telegram private message).
5. A notification when an exchange refuses a key because of its IP address.
6. An integration plugin protocol, separate from the exchange protocol, open to third parties
   later, with the same signing and trust flow as exchange plugins.
7. Two official plugins: `telegram` and `discord`.

## Non-goals (this version)

- Arming, the master password, unlocking, API keys, risk ceilings, connecting exchanges and
  installing plugins from chat. These stay at the computer. Arming always takes the typed phrase.
- Community tooling: a template repository, an SDK in a second language, a packaging tool outside
  the MochiPrep checkout. The protocol must allow them; this version does not build them.
- Script packages (a `.py` or `.js` run by a system interpreter). A package stays one signed
  executable.
- Roles or several owners. Everyone on a plugin's whitelist has the same rights.
- Other platforms (LINE, Slack). The protocol must allow them.
- Fixing the changing IP itself (static IP, VPS egress). Only reporting it is in scope.

## Anti-goals (failure even if it works)

- Chat becomes a way around the arming phrase, the risk engine or an exchange account's ceilings.
- A plugin can do anything beyond the scopes the owner granted it, or anything outside the core's
  command table.
- Someone not on the whitelist learns anything: data or error texts. On Telegram they do not even
  learn that the bot answers. Discord cannot hide that (slash commands are listed, and an
  unanswered one shows "The application did not respond"), so there the owner accepted a
  visible bot that refuses (2026-12-17): see [Commands](#commands).
- A plugin ever sees an exchange key, an AI key or the session token.

## Approaches

| | Approach | Trade-off |
| --- | --- | --- |
| A | Bot built into `mochi-server`, next to `notify.rs` | Fastest, clearest boundary; not installable or removable, not open to others |
| B | Separate bot program talking to the local HTTP API with a new limited token | Isolated; needs a scoped token on the HTTP API and another process to supervise |
| **C (chosen)** | **Integration plugins: signed packages over a JSON Lines protocol, like exchange plugins** | **Installable, removable, open to others later; the most up-front work** |

The owner chose C. They asked whether signing is needed. Kept, because the core cannot verify who
sent a chat command: the plugin reports the sender's platform user id and the core checks that id
against the whitelist. A replaced executable could report a whitelisted id and close positions.
Signature and hash checks before every start ensure the approved file runs. The existing package,
signing, `TRUST <KEYID>` and catalog flow is reused, so the cost for authors is one key pair and
one packaging command per release. Rejected: approving a hash only (no publisher identity, a
prompt on every update) and no check (breaks the AGENTS.md rule that every plugin start is
signature- and hash-verified).

## Design

### Trust boundary

The plugin is trusted to relay faithfully, and nothing more. The core:

- keeps the command table, the whitelist check, scope checks, confirmations, rate limits and the
  audit log;
- never gives the plugin anything but its own config (bot token, chosen chats), the cards it
  should post and the answers to commands it relayed;
- treats every field the plugin sends as untrusted input, validated like an HTTP body.

Scopes bound what a plugin can ask the core to do through the command table. They do not bound
the process: a plugin runs as the same user as MochiPrep, with a cleared environment but no
sandbox, so it can read what that user can, the database and any key not sealed by a master
password included. This is true of exchange plugins today. Approving a plugin therefore trusts
its publisher with full local access, and the approval prompt says so in those words; process
isolation is not part of this design (owner, 2026-12-17, after CodeRabbit's review of PR 65).

### Package, manifest and records

- Same `.mochiplugin` format, same `plugins/<id>/<version>/` layout, same `Installer`, signature,
  hash and target checks before every start, same restart policy.
- The manifest gets a top-level `kind`: absent means `exchange` (every existing manifest),
  `integration` is the new kind. An integration manifest has its own shape (below), checked by
  its own type, so neither kind can be read as the other.
- Ids are one namespace across kinds: an integration cannot take `okx`.
- A new table `integration_plugins` (id, version, publisher_key, official, enabled, approved_at,
  scopes as JSON) mirrors `exchange_plugins`. Exchange flows are untouched. Builder may instead
  add a `kind` column to `exchange_plugins` if that is clearly simpler; say which in the plan.
- The approval prompt shows the scopes the manifest asks for; approving grants exactly those. It
  also states that the plugin runs with full access to this computer's MochiPrep data, and, for
  `act_confirmed`, `instruct` or `settings`, that it can confirm those commands itself (see
  Commands).
  An update asking for more scopes than granted needs approval again, even under the same key.
- Official integration plugins are listed in a separate signed catalog file (for example
  `integrations.json`), built and signed by the release workflow. Released builds read the latest
  release's `plugins.json` and filter only by `protocol_version`, so listing integrations there
  would offer them as exchange plugins to old builds; a separate file is never read by them.

Integration manifest:

```json
{
  "kind": "integration",
  "id": "telegram",
  "name": "Telegram",
  "version": "1.0.0",
  "protocol_version": 1,
  "config_fields": [
    { "name": "token", "label": "Bot token", "secret": true }
  ],
  "domains": ["api.telegram.org"],
  "scopes": ["notify", "read", "act", "act_confirmed", "instruct", "settings"],
  "features": { "buttons": true, "images": true, "mentions": true, "private_messages": true }
}
```

Scopes:

| scope | allows |
| --- | --- |
| `notify` | receiving notification cards for its destinations |
| `read` | read commands |
| `act` | immediate, risk-lowering commands |
| `act_confirmed` | commands that move positions or add risk, each with a confirmation |
| `instruct` | messaging an agent |
| `settings` | the settings in [Commands](#commands) |

`features` only shapes how the core words answers (buttons or typed confirmation codes, an image
or a text table). It grants nothing.

### Protocol

JSON Lines on stdin and stdout, like the exchange protocol: requests with an `id`, replies with an
`outcome`, events with an `event` key. Its own version number, starting at 1. Schema generated
from Rust types into `docs/integration-protocol.schema.json` with the same freshness test; guide
in `docs/INTEGRATION_PROTOCOL.md`. Types live in `mochi-plugin-protocol` under an `integration`
module; the plugin side's serve loop in `mochi-plugin-sdk` over an `Integration` trait, with a
test harness like the exchange one.

Core to plugin:

| method | what it asks |
| --- | --- |
| `hello` | protocol version; the plugin answers with its manifest |
| `configure` | the owner's config values (over stdin only, as exchange credentials are) and the whitelist of platform user ids and chats, so the plugin can ignore everyone else early. Repeated whenever the owner changes them |
| `destinations` | the places it can post to (chats, channels, the owner's private chat), so the routing page can list them |
| `deliver` | post a card to a destination, with or without a ping of named users |
| `respond` | answer an interaction: a card, a chart image (PNG bytes, base64) or a confirmation prompt with its buttons |
| `shutdown` | stop cleanly |

Plugin to core (events):

| event | carries |
| --- | --- |
| `command` | interaction id, platform user id, chat id, whether private, command name, arguments as strings |
| `confirm` | interaction id, platform user id, the confirmation nonce, accept or cancel |
| `status` | connected, reconnecting or refused (bad token), with a redacted reason |

A card is the existing `Message` (colour, mark, title, fields, note) in a neutral form, plus
optional buttons (label and an opaque value the core chose). The plugin renders it in its
platform's way, as `notify_message.rs` does today for Discord embeds and Telegram HTML.

The core masks the plugin's config secrets in every text it receives from the plugin, as it does
for exchange plugins.

### Commands

One table in the core, shared by every platform. Names and arguments below are the core's; a
plugin maps them to slash commands, bot commands or buttons. Account, agent and symbol arguments
are matched by the core against what exists, case-insensitively, by name or id; an ambiguous
name is refused with the choices.

| tier | scope | commands |
| --- | --- | --- |
| read | `read` | `status` (each account: equity, today's and open PnL, armed or not), `positions [account]`, `agents`, `agent <agent>` (status, track record, last decisions), `chart <symbol> [timeframe] [account]`, `signals` |
| act (immediate) | `act` | `pause <agent>`, `stop_all`, `disarm <account>`, `dismiss <signal>` |
| act (confirmed) | `act_confirmed` | `resume <agent>`, `start <agent>`, `close <account> <symbol>`, `execute <signal>` |
| instruct | `instruct` | `tell <agent> <text>` (the existing agent message; the model's answer comes back as a card). `message_agent` runs a cycle at once, so for an agent in AUTO mode on an armed exchange account it is confirmed like `act_confirmed`, the prompt naming the agent, account and that it may trade now; otherwise (paper, SIGNAL, disarmed) it runs at once (owner, 2026-12-17) |
| settings | `settings` | `mode <agent> signal` (immediate), `mode <agent> auto` (confirmed) |

Each runs what its HTTP route runs, checks included, not only the runtime method behind it
(`pause_agent`; for `stop_all` the route's whole sequence: disarm every live account, stop replay,
then `stop_all_agents`; `disarm` with `pause_disarmed_auto_agents`; `dismiss_signal`;
`resume_agent`; `start_agent`; the position close path; for `execute`,
`assert_can_execute_signal` before `execute_signal`, so a signal refused for a disarmed account
stays pending; `message_agent`). Every existing check, the risk engine re-run in
`execute_signal` included, applies unchanged.

A `tell` that `message_agent` queues because the agent is busy is dropped, with a card saying
so, if the agent's mode changes before the cycle that would read it: a confirmation decided for
SIGNAL never carries into an AUTO cycle.

Confirmation: the core answers a confirmed-tier command with a prompt that names exactly what
will happen (agent, account, symbol, size, side) and a nonce bound to that user, chat and command.
It expires after 60 seconds and works once. Only `confirm` with that nonce from the same user runs
it; the action is re-resolved at that moment, and refused if what it would do changed (the
position is gone, the signal expired).

The plugin relays both the command and its confirmation, so the confirmation guards against a
mistaken tap, not against the plugin: a compromised plugin holding `act_confirmed` (or
`instruct`, `settings` for their confirmed commands) can send a command as a whitelisted user and
confirm it itself. Granting those scopes trusts the plugin to run confirmed-tier commands without
the owner, and the approval prompt says so (owner, 2026-12-17). A confirmation path the plugin
cannot see was considered and not chosen.

Not in the table, ever: arm, connect, vault, keys, limits, plugins, agent creation or editing.

Messages from anyone not whitelisted, or from a chat not allowed, get no answer at all on
Telegram, and are counted in the audit log without their text. On Discord the commands are
registered hidden from ordinary members (`default_member_permissions` "0") and usable in private
messages with the bot; anyone not whitelisted who still reaches one gets only an ephemeral
"not available", with no data and no reason (owner, 2026-12-17). Group chats are refused unless the owner added that
chat; private chats with a whitelisted user are always allowed.

Answers go where the command was given. In an allowed group, everyone in that group sees the
answer, whitelisted or not: adding a group is the owner accepting that (owner, 2026-12-17). A
whitelisted user who wants an answer private uses a private chat with the bot. The integrations
page says this next to the group list.

Rate limit: 20 commands a minute per user per plugin; past it, one "slow down" answer, then
silence for the rest of the minute.

Charts: the core renders the PNG (candles, and the agent's entries and exits on that account and
symbol when there are any) from the same candles the web chart uses, so every plugin gets the
same picture. Text in the image is digits only, so one small embedded font is enough.

### Whitelist and routing settings

Settings > Integrations, per plugin:

- its config fields (secrets never shown again, sealed by the master password as notification
  channels are);
- the whitelist: platform user ids (numbers), each with an optional label; allowed group chats;
- enabled or not, its status, its scopes.

Settings > Notifications gains routing: a table of events by destinations. Destinations are the
desktop (off or on only), the existing Discord webhook and Telegram chat, plus each integration
plugin's destinations. Each other cell is off, on, or on with a ping (owner, 2026-12-17):

- in a group or channel, a ping mentions the platform's ping list (Discord `<@id>` with
  `allowed_mentions.users`, today `[]`; Telegram a mention by user id), and "on" mentions no one;
- in a private chat, "on" is delivered silently and a ping is delivered with sound: Telegram's
  `disable_notification`, Discord's `SUPPRESS_NOTIFICATIONS` message flag (4096). The builder
  first checks that bot messages (and the webhook, for the built-in channel) accept that flag;
  if one does not, that destination offers only off and ping;
- each platform has one ping list, chosen by the owner from its whitelist. The built-in Discord
  webhook uses the Discord list; the built-in Telegram chat uses the Telegram list. The existing event switches become the
"built-in" column of this table, so current setups keep sending exactly what they send now.

Events: the four existing (`agent_paused`, `sync_lost`, `reconnect_failed`, `position_changed`)
plus:

- `signal_new`: a suggestion is waiting, with Execute and Dismiss buttons on platforms that have
  them (`execute` still asks for confirmation);
- `ip_refused`: an exchange refused the key because of the caller's IP. As built in phase 1, and
  binding:
  - each exchange plugin's manifest lists its codes for this in `ip_refusal_codes` (OKX `50110`,
    Bybit `10010`, Binance `-2015`); no protocol field and no `RejectKind` variant are added, so
    released cores and plugins read each other unchanged;
  - the core sends it when a sync, or the automatic reconnect of a saved key, is refused with one
    of those codes, once per failing run; a connect the owner starts by hand returns the error;
  - the card names the exchange and account, says to add the IP to the key's allowlist and
    reconnect, and, for Binance, that `-2015` also covers a wrong key or a missing permission;
  - the IP is read from the refusal text by the core, kept only if it parses as an address
    (Binance `-2015` ends "request ip: <ip>"; OKX `50110` reads "Your IP <ip> is not included in
    your API key's IP whitelist", from a third-party error list, unconfirmed against OKX; Bybit
    `10010` carries none);
  - only when the text has no IP, and the owner turned on "look up my public IP" (off by
    default), the core asks `https://api.ipify.org` at that moment, and the card says the IP was
    looked up and may not be the one the exchange saw.

  Superseded original design, kept for the record only: each plugin mapped its codes to a new
  `reject_kind` value `ip_not_allowed` and extracted the IP into an optional protocol field. It
  was dropped because `RejectKind` is a closed enum that a released core could not read.

### Lifecycle

- An enabled, configured integration plugin runs while the backend runs: no idle shutdown.
- Its config is sealed when a master password is set: until unlock the plugin cannot start, and
  the integrations page says so. Unlocking from chat is never possible.
- Crashes follow the exchange plugin restart policy (5 in 10 minutes, then crashed until retry).
- Removing or disabling a plugin stops it first; its destinations drop out of routing.

### Audit

Every command, confirmation and refusal goes to the operation log: plugin id, platform user id,
chat id, command, arguments, outcome. `tell` texts are logged as their length only, as they may
hold anything.

## Testing (for the plan)

- Protocol: wire round trips and the schema freshness test.
- Core: the command table, scopes, whitelist, private and group chat rules, rate limit, nonce
  expiry, single use and re-resolution, using an in-process test plugin as exchange tests do.
- Each plugin: against a fake Telegram Bot API and a fake Discord (HTTP and gateway) in-process,
  never the real services in CI.
- Routing: existing notification tests keep passing unchanged with no routing saved.

## What is decided

- Approach C, signed packages, same trust flow, scopes approved by the owner (owner).
- Both platforms, two plugins (owner).
- Per-event routing and pings chosen by the owner (owner).
- Protocol open to third parties later; v1 builds only the official plugins (owner).
- Answers in an allowed group are visible to the whole group; privacy is a private chat (owner).
- `tell` confirmed only for AUTO agents on armed exchange accounts (owner).
- Discord shows a refusing bot rather than silence; Telegram stays silent (owner).
- Ping meanings and one ping list per platform (owner).

## Calls made in this document (the owner may change them)

- Tiers and which command sits in which, and `mode` as the only setting.
- 60 s confirmations, 20 commands a minute.
- Charts rendered by the core, digits only.
- The IP taken from the exchange's error first; the public IP lookup only as an opt-in fallback.
- A separate `integration_plugins` table.
- Built-in webhook and Telegram channels kept, as routing destinations.
- A separate catalog file for integrations, and the IP mark as an optional field, so released
  builds are not broken.

## Left to the builder

- Discord library (gateway and interactions) and how slash commands are registered.
- Chart library and font.
- Exact wording of cards and prompts, through the existing `Wording` and locale tables.
- Where the routing table is stored (settings key or table).

## Amendments, phase 2 (2026-12-19)

Built in the order the owner chose: 2 protocol and host, 3 command table, 4 Discord, 5 Telegram.
Where this differs from the text above, this section holds.

- Protocol 1 carries only what the core enforces today: `hello`, `configure`, `destinations`,
  `deliver`, `shutdown`, the `status` event and the `notify` scope. `command`, `confirm`,
  `respond`, `features` and the other scopes come in phase 3 with the code that enforces them. A
  manifest asking for an unknown scope is refused.
- A destination says which deliveries it offers (`on`, `ping`); the core does not infer them.
- A plugin's ping list is the whitelisted users marked `ping`. Whether the built-in webhook shares
  the Discord plugin's list is decided in phase 4.
- The official catalog (`integrations.json`) and its release step move to phase 4.
- An official integration is also approved once, with a click, so the owner sees its scopes.
- Records are in a separate `integration_plugins` table; saved configs, the whitelist and the last
  reported destinations are kept with them. Removing a plugin, or replacing it with one signed by
  another key, also removes its config and its notification routes.
- A route is stored under `<plugin id>/<destination id>`. One to a destination the plugin does not
  name right now is kept and sends nothing. If a destination stops offering the chosen delivery,
  the card is sent the other way rather than lost.

## Amendments, phase 3 (2026-12-19)

Where this differs from the text above, this section holds.

- No `features` in the manifest and no typed confirmation codes: a plugin whose platform has no
  buttons cannot offer the commands that ask first. Both planned platforms have buttons.
- `confirm` is not an event of its own. A button is `press` with a `value`, for confirmations and
  for the buttons on a new suggestion alike.
- The 2 minutes are counted from the platform's time of the message, and a command sent before the
  runtime started is refused too.
- `help`, and `start` without an agent, list the commands the plugin may relay.
- Symbols may be typed without `USDT`. Accounts, agents and suggestions go by name or id, and an
  ambiguous name is answered with the choices.
- `tell` asks first only when the agent could place orders on an exchange by itself:
  AUTO, on an armed account.
- `signals` includes suggestions on replay accounts, marked as such.
- The operation log has the sender, the chat, the command and how it ended; of a `tell` only its
  length, and never a confirmation's code.

## Amendments, phase 4 (2026-12-19)

Where this differs from the text above, this section holds.

- The Discord plugin answers people who are not on the list itself and does not relay them, so
  MochiPrep does not count them. A listed person in a channel that is not allowed is told that
  channel's id, which only they can see.
- The built-in Discord webhook keeps its own ping list; it does not share the plugin's.
- Discord's slash commands have an option per argument, joined into the protocol's one `args`.
- An official integration can be installed from Settings. The core downloads it, checks it like an
  upload, and asks for approval in the same dialog.
- Each integration has its own settings page (owner, 2026-12-20). The plugin's manifest declares its
  settings: text, number, switch and choice fields with headings, help, defaults and translations.
  MochiPrep draws and checks them; a plugin never supplies a page or markup. Considered and not
  chosen: a page of the plugin's embedded in the app (it would need `frame-src` loosened and could
  imitate MochiPrep), and one the plugin serves itself (each would need its own sign-in, and it
  cannot be reached remotely).
- Values of settings that are not secret are shown to the owner again. A secret's never is, not even
  after an update that calls the field not secret: its saved value is dropped then.
- The Discord plugin can be set to answer only the person who asked. It is off at first, so the
  earlier choice that a whole allowed channel sees the answers still holds.

## Amendments, phase 5 (2026-12-21)

Where this differs from the text above, this section holds.

- Commands have tiers (owner, 2026-12-21). Some only read and can be opened to everyone in an
  allowed group or channel: `chart` (the market alone) is open at first; `chart_account`, `status`,
  `positions`, `agents`, `agent`, `signals` and the new `trades` are off until the owner ticks
  them. Commands that act, write to an agent or change a setting always need the list. The owner
  chose that people not on the list may use open commands only in allowed chats, never in a
  private chat with the bot. They get 5 a minute each and 30 together, are counted and not logged.
- `configure` carries `open`. A list saved before there was one reads as `chart` alone.
- Choosing from a list (owner, 2026-12-21): `hello` names `features`; with `suggest`, a plugin may
  ask what fits an option as it is typed (symbol, account, agent, signal) and gets up to 25
  `choices`. A command that needs an agent, a suggestion, a pair or a mode and comes without one
  gets a button per choice. A chart has buttons for 15m, 1h and 4h.
- Telegram: one bot by long polling, no webhook. Telegram shows no ids, so a person not on the list
  who writes to the bot privately is named with their id in the plugin's status for 10 minutes,
  and a listed person who uses the bot in a group that is not listed is told its id privately.
  Telegram cannot answer only one person in a group, so a stranger there gets no answer at all.
  A group that becomes a supergroup is named with its new id in the status.
- The command menu is set per chat: everything for listed people's private chats and listed groups'
  listed members, the open commands for the rest of a listed group, nothing elsewhere.
