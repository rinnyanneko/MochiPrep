# Integration plugin protocol

This page is for people who write an integration plugin: a program that posts MochiPrep's notifications to a chat platform. For exchange plugins, see [Plugin protocol](PLUGIN_PROTOCOL.md).

**Status.** This is protocol version 1. It may still change until the first official integration plugin ships, and a plugin that answers a different version is refused. Plugins receive notifications and nothing else: reading account status, changing settings and sending commands from a chat do not exist yet.

A plugin is a program that MochiPrep starts and talks to over its standard input and output. The wire types are Rust types in `crates/mochi-plugin-protocol/src/integration.rs`. The exact JSON shapes are in [`integration-protocol.schema.json`](integration-protocol.schema.json), which is generated from those types: `MOCHI_UPDATE_SCHEMA=1 cargo test -p mochi-plugin-protocol` rewrites it, and the test fails when the file is out of date.

In Rust, implement the `Integration` trait of `crates/mochi-plugin-sdk` and pass it to `serve_integration`, which handles the lines below. `crates/mochi-plugin-sdk/examples/log-integration.rs` is a complete plugin that writes each notification's title to standard error instead of posting it. Any other language works too.

## Lines

Both directions use JSON Lines: one JSON object per line, UTF-8. Only protocol lines may go to standard output. Write logs to standard error. MochiPrep reads them and masks saved secrets, but the released backend prints only its own warnings and errors, so they are not shown anywhere today: tell the owner what matters through a `status` reason or an error text.

**Requests (MochiPrep to plugin).** `{"id": 7, "method": "...", "params": {...}}`. Requests may overlap, and replies may come in any order.

| method | params | what it asks | answer |
| --- | --- | --- | --- |
| `hello` | `protocol_version` | The first request. | the plugin's manifest |
| `configure` | `config`, `users`, `chats` | Take the owner's settings. `config` holds the manifest's config fields by name; `users` and `chats` are the platform ids the owner allows. Sent after every start, and again whenever the owner changes any of it. It replaces what was sent before. | `null` |
| `destinations` | none | Where can the plugin post? Asked after each `connected` status. | a list of destinations |
| `deliver` | `destination`, `delivery`, `users`, `card` | Post one notification. | `null` |
| `shutdown` | none | Stop cleanly, answer, then exit. | `null` |

Answer `configure` once the settings are taken, without waiting for a connection. Report the connection with a `status` event.

**Replies (plugin to MochiPrep).** `{"id": 7, "outcome": {"ok": ...}}` or `{"id": 7, "outcome": {"err": {"kind": "...", "text": "..."}}}`. The `kind` is one of:

- `refused`: the platform said no.
- `unknown`: it may or may not have been done.
- `invalid`: the plugin could not use the request, and nothing was done.

The owner sees `text`. MochiPrep masks saved secrets in it and shortens it, but do not rely on that: never put a config value in an error.

**Events (plugin to MochiPrep).** There is one: `{"event": "status", "state": "...", "reason": "..."}`, sent whenever the connection to the platform changes. `state` is `connected`, `reconnecting` or `refused`; `reason` is optional and shown to the owner. Send `refused` when the platform does not accept the settings, such as a wrong token, then wait for the next `configure`. MochiPrep does not restart a plugin for that.

## Destinations and cards

A destination has an `id` that stays the same across restarts, a `name`, `private` (a chat with one person) and `deliveries`, what it can do:

- `on`: mentions no one. In a private chat it arrives silently.
- `ping`: mentions the given `users` in a group or channel. In a private chat it makes a sound.

Leave out what the platform cannot do. One that cannot post silently in a private chat offers only `ping` there. Name only destinations that belong to the allowed `users` and `chats`. The owner chooses which event goes to which destination in **Settings > Notifications**.

A `card` has `color` (`0xRRGGBB` as a number), `mark` (a symbol for how urgent it is, for platforms without colours), `title`, `fields` (each a `name` and `value`), an optional `note` and `at_ms` (Unix milliseconds). Every text is plain. The plugin escapes it for its platform, and must make sure that no text in a card can mention anyone: only `users` may be mentioned.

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
- `config_fields` are the values the owner fills in, at most 16. A field with `secret: true` is never shown again once saved.
- `domains` are the hosts the plugin talks to. The owner sees them before approving, but MochiPrep cannot enforce them.
- `scopes` is what the plugin asks to do. `notify` (receive notifications) is the only one. An update that asks for more than the owner granted has to be approved again.

## Limits

| what | limit |
| --- | --- |
| allowed users, allowed chats, destinations | 50 each |
| user id | 1 to 20 decimal digits |
| chat id, destination id | 1 to 64 printable ASCII characters, no spaces |
| label, destination name | 64 characters |
| config value | 4096 bytes of UTF-8, no control characters |
| notifications waiting for one plugin | 64; more are dropped |

A destination that breaks a limit is left out; the others still count.

| request | timeout |
| --- | --- |
| `hello` | 10 seconds |
| `configure`, `destinations`, `deliver` | 30 seconds |
| `shutdown` | 5 seconds, then the process is ended |

Deliveries are sent one at a time and never resent, whatever the answer.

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

On Windows the program is `log-integration.exe` and the target `x86_64-pc-windows-msvc`. Upload the package in **Settings > Integrations**, fill in any token, add a chat id, then press **Send test** in **Settings > Notifications**: the result names the destination and says whether the plugin took it.
