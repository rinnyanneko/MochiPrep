# Plugin protocol

This page is for people who write an exchange plugin. Owners should read [Exchanges and exchange plugins](EXCHANGES.md).

A plugin is a program that MochiPrep starts and talks to over its standard input and output. The wire types are Rust types in `crates/mochi-plugin-protocol`. The exact JSON shapes are in [`plugin-protocol.schema.json`](plugin-protocol.schema.json), which is generated from those types: `MOCHI_UPDATE_SCHEMA=1 cargo test -p mochi-plugin-protocol` rewrites it, and the test fails when the file is out of date. The OKX plugin (`crates/mochi-exchange-okx`) is the working example.

The current protocol version is 1. A plugin that answers a different version is refused.

## Lines

Both directions use JSON Lines: one JSON object per line, UTF-8.

**Requests (core to plugin).** `{"id": 7, "method": "...", "params": {...}}`. The `id` pairs a request with its reply. Requests may overlap, and replies may come in any order.

| method | what it asks |
| --- | --- |
| `hello` | The first request. Carries `protocol_version`. The plugin answers with its manifest. |
| `open_session` | Starts a session with the owner's `environment` (`demo` or `live`) and the `credentials` the manifest asked for. |
| `close_session` | Ends a session. |
| `venue` | One trading call inside a session. `params.call` names it (see below). |
| `feed_start`, `feed_stop`, `track`, `untrack` | Start and stop the public price feed, and choose which symbols it follows. |
| `candles` | Recent candles for a symbol and timeframe. |
| `list_instruments` | The exchange's tradable contracts. `fresh` asks for a new read rather than a cached one. |
| `history_bars` | Recorded one-minute bars from a start time, for replay. |

The `venue` calls follow the exchange-neutral `VenueAdapter` in `crates/mochi-exchange`: `account_config`, `contract`, `balance`, `positions`, `positions_history`, `execution_history`, `recent_fills`, `set_leverage`, `place_order`, `get_order`, `cancel_order`, `place_algo`, `pending_algos`, `get_algo`, `cancel_algos`. The calls that need no network (the exchange's name, client order ids, instrument ids and page sizes) are answered from the manifest instead.

**Replies (plugin to core).** `{"id": 7, "outcome": {"ok": ...}}` or `{"id": 7, "outcome": {"err": {...}}}`. An error has a `kind`:

- `rejection`: the exchange refused. Carries `code`, `message`, the owner-facing `display` text, and optionally a `reject_kind`.
- `unknown`: the plugin does not know whether the call took effect. MochiPrep then looks the order up and never sends it again.
- `invalid`: the request was not valid for this exchange.
- `feed`: a feed failure, with its text unchanged.
- `no_session`: the plugin has no open session with that id (never opened, closed, or its worker for it stopped). Carries `session`. Nothing was done. MochiPrep drops the session, fails that call as not done, and opens a new session for the next call. Answer this, not `invalid` or `unknown`, for a `venue` call on a session you do not have, or MochiPrep keeps sending to it.

MochiPrep masks the session's credentials and anything shaped like a key in every error text a plugin sends before it saves or shows it. Do not rely on that: never put credentials in an error.

**Events (plugin to core).** Lines with an `event` key and no request to answer: `quote`, `feed_status`, and `history_progress` while a `history_bars` request is running.

Money, prices and sizes in `venue` calls and answers are decimal strings, never JSON floats. Candles (`candles`, `history_bars`) are the exception: their prices and volume are JSON numbers, as the charts and the replay use them.

## The manifest

The `hello` answer is the plugin's manifest: `id` (lowercase), `name`, `version`, `protocol_version`, `environments`, `credential_fields` (each with `name`, `label` and `secret`), `capabilities`, `domains` (the sites the plugin says it connects to, shown to the owner), `instrument_ids` (a rule that turns a symbol into the exchange's own id, so MochiPrep needs no call to ask), `pages` (the page size of each paged call) and an optional `feed`. See `crates/mochi-exchange-okx/manifest.json`.

## What the plugin may rely on

- It is started with a cleared environment: only `PATH`, and on Windows `SYSTEMROOT` and `TEMP`/`TMP`.
- Credentials arrive in `open_session`, over standard input. Never write them to disk.
- MochiPrep applies the timeouts. `hello`: 10 seconds. A venue call or a feed call: 30 seconds. `history_bars`: 60 seconds since the last `history_progress` event. A call that times out is an unknown outcome.
- A plugin that exits is restarted up to 5 times in 10 minutes, then stays crashed until the owner retries.
- The plugin decides nothing about safety. Refusing a key that can withdraw, arming, resending and the ledger stay in MochiPrep. A plugin should report the key's permissions truthfully and let MochiPrep refuse.

## Packaging and signing

A plugin is installed from a `.mochiplugin` file. It is one JSON object:

```json
{
  "format": 1,
  "manifest": "<the manifest text, exactly as signed>",
  "signature": "<minisign signature text>",
  "publisher_key": "<minisign public key text>",
  "executable": "<the program, base64>"
}
```

The manifest in the package is the plugin's manifest plus two fields, `executable_sha256` (hex sha256 of the program) and `target` (the target triple it was built for, for example `x86_64-pc-windows-msvc`). The signature covers the manifest text byte for byte, so it covers the program too. MochiPrep checks the signature, the hash and the target before every start.

Only prehashed (`ED`) minisign signatures are accepted. That is what `minisign` and `tauri signer` write by default.

### Signing with minisign

1. Make a key pair with an unencrypted secret key. The packaging script reads minisign's own secret key format, and refuses encrypted keys.

       minisign -G -W -p publisher.pub -s publisher.key

   Without the `minisign` program, `node scripts/minisign.mjs keygen --secret publisher.key --public publisher.pub` writes the same kind of files.

2. Write a static manifest file: your manifest without `executable_sha256` or `target`. Pack and sign in one step:

       node scripts/plugin-package.mjs --exe path/to/plugin --manifest manifest.json \
         --target x86_64-pc-windows-msvc --sign-key publisher.key --out myexchange.mochiplugin

   The script adds `executable_sha256` and `target`, signs that manifest text, and writes the package. Every path you pass must be inside the MochiPrep checkout, the current directory, the system temp directory or, on GitHub Actions, `$RUNNER_TEMP`; copy files there first if they live elsewhere.

3. Publish the public key and its key id where owners can find it, apart from where they download the plugin. The owner approves your plugin by typing `TRUST` and the key id: 16 upper-case hex digits, shown in the key's first line (`minisign public key: 0123456789ABCDEF`).

### Official plugins

Official packages are signed with the MochiPrep updater key, and each release lists them in a signed `plugins.json`. A package signed with any other key is third-party, whatever it says about itself.
