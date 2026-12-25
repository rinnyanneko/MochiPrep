# Plugin protocol

This page is for people who write an exchange plugin. Owners should read [Exchanges and exchange plugins](EXCHANGES.md). A plugin that posts notifications to a chat platform uses a different protocol: see [Integration plugin protocol](INTEGRATION_PROTOCOL.md).

A plugin is a program that MochiPrep starts and talks to over its standard input and output. The wire types are Rust types in `crates/mochi-plugin-protocol`. The exact JSON shapes are in [`plugin-protocol.schema.json`](plugin-protocol.schema.json), which is generated from those types: `MOCHI_UPDATE_SCHEMA=1 cargo test -p mochi-plugin-protocol` rewrites it, and the test fails when the file is out of date. The OKX plugin (`crates/mochi-exchange-okx`) is the working example, and the Bybit plugin (`crates/mochi-exchange-bybit`) is a second one: it declares no trailing stops and `attached_algo_ids: false`. The Binance plugin (`crates/mochi-exchange-binance`) is a third: it declares `attached_protection: false`, `replaces_lost_stops: true`, `trailing_spread: false` and `instruments_partial: true` (its public specs lack the leverage brackets a signed read supplies).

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
| `market_summary` | Optional: one row per tradable contract, all in one answer. See below. |

The `venue` calls follow the exchange-neutral `VenueAdapter` in `crates/mochi-exchange`: `account_config`, `contract`, `balance`, `positions`, `positions_history`, `execution_history`, `recent_fills`, `set_leverage`, `place_order`, `get_order`, `cancel_order`, `place_algo`, `pending_algos`, `get_algo`, `cancel_algos`. The calls that need no network (the exchange's name, client order ids, instrument ids and page sizes) are answered from the manifest instead.

**Replies (plugin to core).** `{"id": 7, "outcome": {"ok": ...}}` or `{"id": 7, "outcome": {"err": {...}}}`. An error has a `kind`:

- `rejection`: the exchange refused. Carries `code`, `message`, the owner-facing `display` text, and optionally a `reject_kind`.
- `unknown`: the plugin does not know whether the call took effect. MochiPrep then looks the order up and never sends it again.
- `invalid`: the request was not valid for this exchange.
- `feed`: a feed failure, with its text unchanged.
- `no_session`: the plugin has no open session with that id (never opened, closed, or its worker for it stopped). Carries `session`. Nothing was done. MochiPrep drops the session, fails that call as not done, and opens a new session for the next call. Answer this, not `invalid` or `unknown`, for a `venue` call on a session you do not have, or MochiPrep keeps sending to it.

MochiPrep masks the session's credentials and anything shaped like a key in every error text a plugin sends before it saves or shows it. Do not rely on that: never put credentials in an error.

**Events (plugin to core).** Lines with an `event` key and no request to answer: `quote`, `feed_status`, `history_progress` while a `history_bars` request is running, and `account_update` (`{"event":"account_update","session":N}`) when the exchange's private stream says session N's orders, positions or balance changed. The core answers an `account_update` only by syncing that account sooner, over the venue calls; it reads nothing else from it. The SDK's `mochi_plugin_sdk::private` keeps such a stream open for a plugin that implements `Exchange::account_stream`.

Money, prices and sizes in `venue` calls and answers are decimal strings, never JSON floats. Candles (`candles`, `history_bars`) are the exception: their prices and volume are JSON numbers, as the charts and the replay use them.

**The market summary.** An agent that chooses its own pairs (**AUTO** in the agent form) reads its whole exchange through `market_summary`. MochiPrep asks for it only when the manifest declares it. The answer is a list with one row for each contract the plugin's `list_instruments` would offer: `symbol`, `last`, `bid`, `ask`, `open24h` (the price 24 hours ago), `high24h`, `low24h` and `turnover24h` (in USDT; an exchange that counts only coins, as OKX does, gives those coins at the last price, which is an estimate), all decimal strings, and `listedAt`, when the exchange listed it, in milliseconds. Leave out a contract with a price or a turnover the exchange did not give, or gave in more than 64 characters, and leave `listedAt` out of a row when it is not known; never fill in a guess. The SDK's `mochi_plugin_sdk::feed::summary_row` applies these rules, and `PublicFeed` keeps the answer for a minute.

## The manifest

The `hello` answer is the plugin's manifest: `id` (lowercase), `name`, `version`, `protocol_version`, `environments`, `credential_fields` (each with `name`, `label` and `secret`), `capabilities`, `domains` (the sites the plugin says it connects to, shown to the owner), `instrument_ids` (a rule that turns a symbol into the exchange's own id, so MochiPrep needs no call to ask), `pages` (the page size of each paged call) and an optional `feed`. See `crates/mochi-exchange-okx/manifest.json`.

Optional fields added after the first release, all safe to leave out: `capabilities.attached_algo_ids` (default `true`; `false` means attached stop-loss and take-profit legs get ids from the exchange, so the plugin reports each with `parent_client_order_id` and `leg` (`sl` or `tp`) and the core looks one up with `get_algo`'s `attached`), `can_transfer` and `account_mode_issue` (`not_unified`, `not_isolated_margin`, `multi_assets` or `portfolio_margin`) in the `account_config` answer.

More optional fields, each left out when at its default, so a plugin that does not know them keeps working unchanged:

- `capabilities.attached_protection` (default `true`): the exchange attaches stop-loss and take-profit legs to the entry order itself. `false` means it has no such bracket, so the core places the protective orders after the entry fills.
- `capabilities.replaces_lost_stops` (default `false`): the owner's one exception to never resending (see `AGENTS.md`) applies, with `attached_protection` `false`: a fill's stop that two lookups by its client id, at least `FILL_STOP_REPLACE_AFTER_MS` (65 s) apart, find does not exist is placed once more under a new id. Without it, such a stop is never placed again and its fill stays reported as unprotected. Declare `true` only for an exchange that refuses a signed request older than its receive window of at most 5 s, and whose lookup by client id answers "no such order" only when it has none. Only the Binance plugin declares it.
- `capabilities.account_stream` (default `false`): the plugin sends `account_update` events. Without it the core does not listen for them, and the account syncs every 5 seconds as before.
- `capabilities.native_protection.trailing_spread` (default `true`): the exchange's trailing stop can take its callback as a price distance (a spread), not only as a ratio. `false` means it cannot (Binance's callbackRate is a percentage only).
- `capabilities.native_protection.trailing_stages` (default `false`): the exchange holds several trailing stops on one position at once. Each is an algo of its own with its own `size` and `activation_price`, and none of them may ever do more than close the position. Without it, the core refuses staged trailing stops before anything is sent. OKX declares it.
- `feed.instruments_partial` (default `false`): the feed's instrument specs may lack fields (maximum leverage, maintenance margin rate) that only a signed per-account read supplies. The core then holds such a pair as pending, not tradable, until a bracket read completes it.
- `feed.market_summary` (default `false`): the plugin answers `market_summary`. Without it the core never sends that request, and the agent form asks the owner to update the plugin before **AUTO** can be used on that exchange.
- `ip_refusal_codes` (default empty): the exchange's refusal codes that mean the caller's IP is not on the key's allowlist. When a sync or the automatic reconnect of a saved key is refused with one of them, the core tells the owner, with the IP when the refusal's text contains one; a connect the owner starts by hand returns the error instead. OKX declares `50110`, Bybit `10010` and Binance `-2015`.
- `side`, `size`, `entry_price`, `exit_price`, `gross_pnl`, `fees_paid` and `funding_paid` on a closed position (`positions_history`): what the History page shows beside the result. A missing one is shown as unknown. `side` is `long` or `short`, and is for a row whose `direction` must stay out because it is not a whole position; without it the core shows `direction`. `size` is in contracts: the most the position held or, where the exchange reports one row per closing order, what that order closed. `gross_pnl` leaves out fees and funding. `fees_paid` and `funding_paid` are positive when paid and negative when received. The core reads the recorded history again once when any of these amounts first appears.
- `side`, `price`, `realized_pnl` and `fee` on a fill (`recent_fills`): for an exchange whose `positions_history` is always empty, so that the alert of a closed position can say what it made. `realized_pnl` is what that fill realized before fees, zero when it opened. `fee` is in USDT, positive when paid and negative for a rebate, and is left out when it was charged in anything else. Without `side` or `realized_pnl`, the alert says the result could not be read. Only the Binance plugin sends them.
- `max_leverage` (a whole number) and `maintenance_margin_rate` (a decimal string ratio) in the `contract` answer, both absent when the exchange does not report them.
- `permissions_unverified` (default `false`) in the `account_config` answer: the exchange has no endpoint that reports the key's permissions (Binance Demo), so `can_withdraw`, `can_transfer` and `can_trade` were not read. Only a demo environment may answer it, and the core warns that it could not check the key.

## Values the core reads

The core compares some row fields with exact strings. An exchange that words them otherwise must translate, because the engine decides nothing from the exchange's own words. Each comparison is strict, so the field must be a JSON string (`{"text":"…"}`), never a number: `{"scalar":"3"}` is not `"3"`. This list is what `crates/mochi-exchange/src/engine` compares today.

- **Sizes** are in contracts. `size` times the instrument's contract value (`contract_value`) gives base units, and the core multiplies and divides by it itself. A position's `size` is signed in one-way mode (negative is short).
- **Order `state`** (`get_order`):
  - `filled` marks the order filled;
  - `canceled` and `mmp_canceled` mark it canceled;
  - anything else, `live` and `partially_filled` included, leaves it open.
  - Retiring a pending protection also treats `partially_filled`, `filled`, `canceled` and `mmp_canceled` as "the entry has been touched", and any `filled_size` above zero counts as filled.
- **Algo `state`**: `live` and `partially_effective` are alive (still working). Any other state, `effective` and `canceled` included, is not.
- **`capabilities.native_protection`**: a kind declared `false` is refused before anything is sent, as `UNSUPPORTED_PROTECTION: <name> does not hold trailing stops` (or `stop losses`, `take profits`), on an entry and on a protection change. Removing protection and closing a position stay allowed.
- **Attached legs**, when `capabilities.attached_algo_ids` is `false`: a pending algo that carries no client id of ours is ours only when its `parent_client_order_id` is exactly the client order id the entry was sent with and its `leg` is exactly `sl` or `tp`, on the entry's own instrument. An algo that carries any client id is matched by that id alone, never by its parent. Any other algo is shown as external and never cancelled.
- **Algo `order_type`**: `move_order_stop` is a trailing stop, and the core shows it from its ratio, spread and activation price. Other values are read as ordinary conditional algos.
- **`position_side`**: `net` is the only value that counts, on fills, bills and closed positions. Open positions are one-way (`one_way_mode`) and the core reads the side from the sign of `size`. A closed position's `direction` is `long` or `short`.
- **`close_type`** on a closed position: `1` partly closed, `2` closed, `3` liquidated, `4` partly liquidated, `5` and `6` auto-deleveraged. The Arena and the alert of a close count `2`, `3` and `6` as a completed position. Anything else, or none, is shown as closed.
- **`margin_mode`**: `isolated` is the only value the core accepts on a position or closed position. Anything else is not shown or counted.
- **Fill `sub_type`**: `3` is an opening buy, `4` an opening sell, `5` a closing sell and `6` a closing buy. The core matches these to tell an entry fill from an exit fill. An exchange that does not say whether a fill opened or closed sends `1` for a buy and `2` for a sell: the core then tells it from the side of the position. Other values are ignored. A fill's `side` is `buy` or `sell`.
- **Bill `side`**: `buy` or `sell`, compared with the side of the order the bill belongs to.
- **Trade ids** (`trade_id` on positions, orders, fills and bills): a decimal integer in a string. A positive id is an ordinary fill, ordered by size. A negative id is a liquidation or ADL (auto-deleverage) fill, which the core treats as a system fill that can change the position without advancing the ordinary trade id. A zero, a non-integer or a missing id is not an ordinary trade. A trade id and a fill time (`fill_ms`) must both be positive for the core to record an execution.
- **Bill ids** (`bill_id`): a decimal integer in a string, required on every row of `execution_history`. A page is newest first. `after` asks for bills older than it, so every id on the next page must be below `after`; a page that does not move below it is an error. A page shorter than `pages.execution_history` in the manifest is the last.
- **`positions_history(after)`**: pages by update time, newest first. `after` (ms) is exclusive: the page holds rows updated before it.
- **Times** (`fill_ms`, `created_ms`, `updated_ms`): whole milliseconds, in a string. Ids and times that are not plain numbers are dropped.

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

### MochiPrep's own plugins

MochiPrep's own packages (`official` in the code and the API, **By MochiPrep** on the page) are signed with the MochiPrep updater key, and each release lists them in a signed `plugins.json`. A package signed with any other key is third-party, whatever it says about itself.
