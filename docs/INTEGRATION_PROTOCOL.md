# Integration plugin protocol

This page is for people who write an integration plugin: a program that posts MochiPrep's notifications to a chat platform, and passes on what its people ask there. For exchange plugins, see [Plugin protocol](PLUGIN_PROTOCOL.md).

**Status.** This is protocol version 1. It may still change until the first release with MochiPrep's own Discord and Telegram plugins (`crates/mochi-integration-discord`, `crates/mochi-integration-telegram`), and a plugin that answers a different version is refused. Fields and events added since then are optional: `hello` names what the core can do in `features`, and a plugin uses only those.

A plugin is a program that MochiPrep starts and talks to over its standard input and output. The wire types are Rust types in `crates/mochi-plugin-protocol/src/integration.rs`. The exact JSON shapes are in [`integration-protocol.schema.json`](integration-protocol.schema.json), which is generated from those types: `MOCHI_UPDATE_SCHEMA=1 cargo test -p mochi-plugin-protocol` rewrites it, and the test fails when the file is out of date.

In Rust, implement the `Integration` trait of `crates/mochi-plugin-sdk` and pass it to `serve_integration`, which handles the lines below. `crates/mochi-plugin-sdk/examples/log-integration.rs` is a complete plugin that writes each notification's title to standard error instead of posting it, and takes its commands from a text file instead of a chat. Any other language works too.

## Lines

Both directions use JSON Lines: one JSON object per line, UTF-8. Only protocol lines may go to standard output. Write logs to standard error. MochiPrep reads them and masks saved secrets, but the released backend prints only its own warnings and errors, so they are not shown anywhere today: tell the owner what matters through a `status` reason or an error text.

**Requests (MochiPrep to plugin).** `{"id": 7, "method": "...", "params": {...}}`. Requests may overlap, and replies may come in any order.

| method | params | what it asks | answer |
| --- | --- | --- | --- |
| `hello` | `protocol_version`, `features` | The first request. `features` lists what this core can do beyond protocol 1 as it first was: `suggest` (see [Choosing from a list](#choosing-from-a-list)). An older core sends none. | the plugin's manifest |
| `configure` | `config`, `users`, `chats`, `open` | Take the owner's settings. `config` holds the manifest's config fields by name; `users` and `chats` are the platform ids the owner allows; `open` names the commands anyone in one of those chats may use (see [Open commands](#open-commands)). Sent after every start, and again whenever the owner changes any of it. It replaces what was sent before. | `null` |
| `destinations` | none | Where can the plugin post? Asked after each `connected` status. | a list of destinations |
| `deliver` | `destination`, `delivery`, `users`, `card` | Post one notification. | `null` |
| `respond` | `interaction`, `answer` | Answer a command or a pressed button, where it was given. See [Commands](#commands). | `null` |
| `shutdown` | none | Stop cleanly, answer, then exit. | `null` |

Answer `configure` once the settings are taken, without waiting for a connection. Report the connection with a `status` event.

**Replies (plugin to MochiPrep).** `{"id": 7, "outcome": {"ok": ...}}` or `{"id": 7, "outcome": {"err": {"kind": "...", "text": "..."}}}`. The `kind` is one of:

- `refused`: the platform said no.
- `unknown`: it may or may not have been done.
- `invalid`: the plugin could not use the request, and nothing was done.

The owner sees `text`. MochiPrep masks saved secrets in it and shortens it, but do not rely on that: never put a config value in an error.

**Events (plugin to MochiPrep).** `command` and `press` are described in [Commands](#commands), `suggest` in [Choosing from a list](#choosing-from-a-list). The other is `{"event": "status", "state": "...", "reason": "..."}`, sent whenever the connection to the platform changes. `state` is `connected`, `reconnecting` or `refused`; `reason` is optional and shown to the owner. Send `refused` when the platform does not accept the settings, such as a wrong token, then wait for the next `configure`. MochiPrep does not restart a plugin for that.

## Destinations and cards

A destination has an `id` that stays the same across restarts, a `name`, `private` (a chat with one person) and `deliveries`, what it can do:

- `on`: mentions no one. In a private chat it arrives silently.
- `ping`: mentions the given `users` in a group or channel. In a private chat it makes a sound.

Leave out what the platform cannot do. One that cannot post silently in a private chat offers only `ping` there. Name only destinations that belong to the allowed `users` and `chats`. The owner chooses which event goes to which destination in **Settings > Notifications**.

A `card` has `color` (`0xRRGGBB` as a number), `mark` (a symbol for how urgent it is, for platforms without colours), `title`, `fields` (each a `name` and `value`), an optional `note`, `at_ms` (Unix milliseconds) and `buttons`, often none, each a `label` and a `value` (see [Commands](#commands)). Every text is plain. The plugin escapes it for its platform, and must make sure that no text in a card can mention anyone: only `users` may be mentioned.

## Commands

The plugin decides nothing about a command. It says what was typed, by whom and where, and shows the answer. MochiPrep holds the list of commands, checks the sender, and runs them.

```json
{"event": "command", "interaction": "8812-77", "user": "42", "chat": "-100123", "private": false, "sent_at_ms": 1797681600000, "name": "close", "args": "Main BTCUSDT long"}
{"event": "press", "interaction": "8812-78", "user": "42", "chat": "-100123", "private": false, "sent_at_ms": 1797681609000, "value": "confirm:5f0c..."}
```

- `interaction` is the platform's own id of this message or press. `respond` names it, and the same id never runs twice.
- `user` and `chat` are the platform's ids of who sent it and where. Take them from the platform, never from the text. `private` says that the chat is between the bot and that person.
- `sent_at_ms` is the platform's time of the message, not the plugin's. Where the platform gives none for a press, use the time you read it, and pass the press on only after the platform took your answer to it. A command older than 2 minutes, or sent before MochiPrep started, is not run: otherwise one typed while the computer was off would close a position hours later.
- `args` is everything after the name, as typed. Do not split or trim it. A plugin that asks for the agent and the message of a `tell` apart puts the character U+001F (`\u001f` in JSON) between them, which ends the name: with a space, an agent called "Momo buy" would get the "buy less" meant for "Momo".
- `value` is the pressed button's, unchanged.

Every command that is well formed gets at most one `respond` each time it is handed over, and never runs twice. Handed over again soon, it gets none; much later, it may be refused as too old. The `answer` is one of:

- `{"kind": "card", "card": {...}, "image": "..."}`: show the card, its buttons, and the image if there is one (a PNG in base64).
- `{"kind": "denied"}`: the sender is not on the owner's list. Say nothing to them. Where the platform insists on an answer, give the shortest one only they can see.
- `{"kind": "choices", "choices": [...]}`: only for a `suggest`.

A plugin may refuse by itself, without passing the command on, whom `configure` did not name, and a chat it did not name. It may tell a listed person the id of a chat that is not listed, so the owner can add it. It never carries out or confirms anything by itself: MochiPrep checks the sender, the chat and the scope again for everything it is handed. Where the platform wants a sign of life first ("thinking"), give it before passing the command on, and do not pass it on when the platform no longer takes one: the person was told that it failed, and will try again.

A person may ask 20 times a minute. The next command or press gets a card that says so, and those after it get no answer until the minute is over.

There may be no answer at all: the plugin was stopped, the same `interaction` came twice, the sender keeps going past the limit, or too many commands or answers are waiting. Answers may come in another order than the commands.

| command | scope | what it does |
| --- | --- | --- |
| `help` | any | Lists the commands the plugin may pass on. So does `start` without an agent, which Telegram sends when someone opens a chat. |
| `status` | `read` | Each account's equity, today's result and whether it is armed |
| `positions [account]` | `read` | Open positions |
| `agents`, `agent <agent>` | `read` | The agents; one agent's result and last decisions |
| `signals` | `read` | Suggestions waiting for the owner |
| `chart <symbol> [timeframe] [account]` | `read` | 120 candles as an image, with the account's fills, and buttons for other timeframes |
| `trades [account]` | `read` | The latest fills |
| `pause <agent>`, `stop_all`, `disarm <account>`, `dismiss <signal>` | `act` | What the same buttons in the app do, at once |
| `start <agent>`, `resume <agent>`, `close <account> <symbol> [long\|short]`, `execute <signal>` | `act_confirmed` | Asks first |
| `tell <agent> <text>` | `instruct` | Runs one cycle of the agent with the message. Asks first when the agent could place orders on an exchange by itself (AUTO, on an armed account). |
| `mode <agent> signal\|auto` | `settings` | `auto` asks first |

Arming an account, limits, keys and adding or removing anything stay in the app.

"Asks first" is a card with two buttons, **Confirm** and **Cancel**. Only the person who asked can press them, in the same chat, once, within 60 seconds. A press that is told too many commands are running does not count. If what would happen has changed by then, nothing is done. A card about a new suggestion has **Execute** (with `act_confirmed`) and **Dismiss** (with `act`). Pass on only real presses: the plugin relays the confirmation too, so nothing in MochiPrep can tell a press from one the plugin made up, and the owner is told that before approving these scopes.

A command that needs an agent, a suggestion, a pair or a mode and comes without one gets a card with a button for each, which runs the command with it. A button's `value` may then hold spaces, such as `chart:BTCUSDT 4h`: pass it on unchanged.

MochiPrep writes the commands of people on the list to its operation log with the sender, the chat and the result. The text of a `tell` is left out, and so is everything after the name of a command that was not understood or not allowed. Attempts by anyone else are only counted, and a command that gets no answer is not logged.

## The manifest

The `hello` answer is the plugin's manifest:

```json
{
  "kind": "integration",
  "id": "log-example",
  "name": "Log example",
  "version": "1.0.0",
  "protocol_version": 1,
  "config_fields": [{ "name": "token", "label": "Token", "secret": true }],
  "domains": ["api.example.com"],
  "scopes": ["notify"]
}
```

- `kind` is always `integration`. It is what tells this manifest from an exchange's.
- `id` is lowercase and shares one namespace with exchange plugins. `okx`, `bybit` and `binance` are refused.
- `config_fields` are the values the owner fills in, at most 16. MochiPrep draws them on the plugin's page; see [Settings](#settings).
- `translations` is optional: the texts of `config_fields` in other languages.
- `domains` are the hosts the plugin talks to. The owner sees them before approving, but MochiPrep cannot enforce them.
- `scopes` is what the plugin asks to do: `notify` (receive notifications), and `read`, `act`, `act_confirmed`, `instruct` and `settings` for the [commands](#commands) above. Ask only for what the plugin needs. An update that asks for more than the owner granted has to be approved again.

### Settings

A plugin has no page of its own. It declares its settings, and MochiPrep draws them, checks what the owner types and sends the result in `configure`:

```json
{
  "config_fields": [
    { "name": "token", "label": "Bot token", "secret": true, "help": "Your application > Bot > Reset Token" },
    { "name": "limit", "label": "Posts per minute", "secret": false, "type": "number", "min": 1, "max": 60, "default": "20", "section": "Posting" },
    { "name": "quiet", "label": "Post quietly", "secret": false, "type": "toggle", "default": "false" },
    { "name": "size", "label": "Card size", "secret": false, "type": "select", "default": "full",
      "options": [{ "value": "full", "label": "Full" }, { "value": "short", "label": "Short" }] }
  ],
  "translations": { "zh-Hant": { "Bot token": "機器人權杖", "Post quietly": "安靜發送" } }
}
```

| key | meaning |
| --- | --- |
| `type` | `text` (when left out), `number`, `toggle` or `select` |
| `secret` | Text that is never shown again once saved. If an update calls such a field not secret, the owner has to fill it in again. |
| `optional` | The owner may leave it empty. It is then not in `config`, unless it has a `default`, which is sent instead. Only for `text` and `number`. |
| `default` | Sent until the owner chooses. `toggle` and `select` need one, and a secret cannot have one. |
| `help` | Shown under the field |
| `section` | A heading above this field and those after it |
| `options` | The choices of a `select`, each a `value` and a `label` |
| `min`, `max` | The least and most a `number` may be |

Every value is a string: a number is written as `20`, a toggle is `true` or `false`, and a select is the `value` of an option. A saved value that an update no longer allows is replaced by the default.

`translations` maps a language (`zh-Hant`, `zh-Hans` or `ja`) to the English text and its translation. It covers labels, help, headings and option labels. One that is missing is shown in English, and one for a text the fields do not have is refused. All texts are shown as plain text.

## Open commands

The owner may let anyone in an allowed chat use some commands that only read. `configure` names them in `open`: `chart` (the market alone), `chart_account` (a chart that names an account), `status`, `positions`, `agents`, `agent`, `signals` and `trades`. Commands that trade, write to an agent or change a setting are never open. `help` is open whenever anything is.

Pass on a command from someone not in `users` when it is one of `open` and was given in a chat of `chats`. MochiPrep checks it again, so a plugin that cannot tell a chart with an account from one without may pass both on. Do the same with a press whose `value` is an open command, `:` and what it takes, such as `chart:BTCUSDT 4h`. Elsewhere, a person not in `users` still gets nothing. People not on the list may give 5 commands a minute each and 30 a minute together; past that, they get no answer. Their commands are counted, not logged.

## Choosing from a list

Where the platform suggests while someone types, a plugin may ask MochiPrep what fits. Only when `hello` named `suggest`:

```json
{"event": "suggest", "interaction": "8812-79", "user": "42", "chat": "-100123", "private": false, "sent_at_ms": 1797681612000, "name": "chart", "option": "symbol", "typed": "bt"}
```

`option` is `symbol`, `account`, `agent` or `signal`; `typed` is what is typed so far. MochiPrep answers with one `respond` whose answer is `{"kind": "choices", "choices": [{"name": "BTCUSDT (open)", "value": "BTCUSDT"}, ...]}`, best first: show `name`, fill in `value`. The list is empty for someone who may not use the command, and for anything MochiPrep does not suggest. A suggestion runs nothing and is not logged. A person may ask 120 times a minute; past that, they get no answer. If the platform stops waiting first, show nothing.

## Limits

| what | limit |
| --- | --- |
| allowed users, allowed chats, destinations | 50 each |
| user id | 1 to 20 decimal digits |
| chat id, destination id | 1 to 64 printable ASCII characters, no spaces |
| label, destination name | 64 characters |
| label, heading and option label of a setting | 1 to 64 characters |
| help of a setting | 300 characters |
| options of a `select` | 2 to 20, each `value` 1 to 64 printable ASCII characters, no spaces |
| config value | 4096 bytes of UTF-8, no control characters |
| notifications waiting for one plugin | 64; more are dropped |
| `interaction` | 1 to 128 printable ASCII characters, no spaces |
| command name | 32 characters |
| `args` | 4096 characters |
| `value` of a button | 64 bytes, which Telegram also allows at most |
| choices in one answer | 25, each `name` 1 to 100 characters and `value` 1 to 100 bytes |
| commands from one person | 20 a minute |
| commands running at once | 8, not counting `act` |

A destination that breaks a limit is left out; the others still count. A command that breaks one is dropped without an answer.

| request | timeout |
| --- | --- |
| `hello` | 10 seconds |
| `configure`, `destinations`, `deliver`, `respond` | 30 seconds |
| `shutdown` | 5 seconds, then the process is ended |

Deliveries are sent one at a time and never resent, whatever the answer. `respond` does not wait for them. A plugin that leaves three `deliver` or `respond` requests in a row unanswered, in the order they were sent, is restarted.

## What the plugin may rely on

- An enabled plugin whose settings are filled in runs as long as MochiPrep does. With a master password set, it starts only after the owner unlocks.
- It is started with a cleared environment: only `PATH`, and on Windows `SYSTEMROOT` and `TEMP`/`TMP`.
- Settings arrive only in `configure`, over standard input. Never write them to disk.
- A plugin that exits is restarted up to 5 times in 10 minutes and configured again each time. After that it stays stopped until the owner presses **Retry**.

Plugins are not sandboxed. A plugin runs as the owner and can read whatever the owner's account can, and MochiPrep says so before every approval. An integration plugin is never sent exchange or AI keys, only its own settings.

## Packaging

An integration is packed and signed exactly like an exchange plugin: see [Packaging and signing](PLUGIN_PROTOCOL.md#packaging-and-signing). To try the example:

    cargo build -p mochi-plugin-sdk --example log-integration
    target/debug/examples/log-integration --manifest > target/log-integration.json
    node scripts/minisign.mjs keygen --secret target/example.key --public target/example.pub
    node scripts/plugin-package.mjs --exe target/debug/examples/log-integration \
      --manifest target/log-integration.json --target x86_64-unknown-linux-gnu \
      --sign-key target/example.key --out target/log-integration.mochiplugin

On Windows the program is `log-integration.exe` and the target `x86_64-pc-windows-msvc`. Upload the package in **Settings > Integrations**, fill in any token and the path of an empty text file, add yourself with any number as the user id and a chat id, then press **Send test** in **Settings > Notifications**: the result names the destination and says whether the plugin took it. Add a line such as `status` to the text file, and the answer appears in a file beside it whose name ends in `.answers`.
