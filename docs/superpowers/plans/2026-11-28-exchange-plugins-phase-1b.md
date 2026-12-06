# Exchange plugins (phase 1b) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Take OKX out of `mochi-server`. Each exchange becomes a signed plugin program that the server starts as a child process and talks to in JSON Lines over stdin/stdout. OKX trading and the OKX public market feed run in the first plugin, `mochi-exchange-okx`, and OKX behaviour stays the same.

**Architecture:**
- A new crate, `mochi-plugin-protocol`, owns the wire messages. The neutral venue types move into it from `mochi-exchange`, and `mochi-exchange` re-exports them.
- A new crate, `mochi-plugin-host`, owns:
  - the link to a plugin: spawn, handshake, request ids, timeouts, crash and restart, and stderr redaction;
  - `PluginVenue`, which implements `VenueAdapter` over that link;
  - package verification (minisign), installation and approval.
- `mochi-okx` keeps the OKX client, the adapter and the fake, and gains the public feed from `mochi-market`. The new binary crate `mochi-exchange-okx` serves the protocol on top of it.
- Tests run the same `serve` function inside the server's own process, over in-memory pipes. Only the `test-seams` feature can do that, so the protocol is exercised end to end without spawning a process.

**Tech Stack:** Rust 1.99, tokio (`process`, `io-util`), serde_json, `minisign-verify`, `schemars` (dev only, for the schema file). Node scripts for packaging and signing.

**Spec:** `docs/superpowers/specs/2026-11-27-modular-exchanges-design.md` (sections 1, 2, 2b, 3, 4, 5, and phase 1b in section 8).

## Global Constraints

- **Branch and PR.** Branch `claude/exchange-plugins-phase-1b`, cut from `origin/dev` at 78dd3ba. One PR to `dev`, never merged by us.
- **Commits and pushing.**
  - Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
  - Before pushing, `gh api user -q .login` must print `rinnyanneko`.
  - Run CodeRabbit against `dev` before pushing.
- **OKX behaviour unchanged.** Every OKX text stays byte-identical: refusals, errors, feed status texts and `OFFLINE_TEXT`. Database contents and the golden fixtures stay the same too. `crates/golden` is not regenerated.
- **Tests and build environment.** `cargo test --workspace` passes after every task. Run it with the build environment in the handover note:
  - `CARGO_TARGET_DIR=C:\Users\rinny\Documents\GitHub\MochiPrep\target`
  - `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`
  - `TMP` and `TEMP` set to `...\target\tmp-frosty`
  - Use `-j 1` when linking fails with LNK1104.
- **Where OKX code may live.** After Task 6, `mochi-server` has no normal dependency on `mochi-okx` or on the OKX parts of `mochi-market`. Only its dev-dependencies may name `mochi-exchange-okx` (feature `fake`).
- **Safety rules stay in the core.** A plugin only translates calls. The core decides refusals, arming, resending, the ledger and withdraw-key refusal (spec section 1). The plugin never sees the master password, the data key, AI keys, or another exchange's credentials.
- **Decimals.** Money, prices and sizes in the protocol are decimal strings or `VenueField` text, never JSON floats.
- **Credentials.** They go to the plugin only over stdin. The core keeps them in `Runtime` memory as `Zeroizing<String>`, and they are never logged. The plugin child gets a cleared environment: only `PATH`, plus `SYSTEMROOT` and `TEMP`/`TMP` on Windows. That keeps it from seeing `MOCHIPREP_*` or anything else.
- **Signatures.** An unsigned plugin, or one whose signature or hash does not match, never starts. Both are checked before every start (spec section 3). The `test-seams` in-process source is the only exception, and nothing outside tests can reach it.
- **Offline.** `MOCHIPREP_OFFLINE=1` starts no plugin's public feed and downloads nothing.
- **Exchange ids.** The manifest id is lowercase (`okx`). `ExchangeId` is that id upper-cased (`OKX`), so `OKX_DEMO` and `OKX_LIVE` keep working.
- **Placeholders.** No code for Bybit, Binance or Pionex in this phase. Capability fields exist only where the OKX plugin declares a real value.

## Rulings made while planning (owner may overturn)

- **Instrument ids.** The engine's `instrument_id` is a sync trait call, so the manifest declares the rule as data: `InstrumentIdRule { quote_suffix: "USDT", template: "{base}-USDT-SWAP", keep_if_contains: "-" }`, with the empty string kept unchanged. That is exactly `OkxAdapter::instrument_id` today. A sync RPC is not possible from the engine.
- **Client ids.** `to_cl_ord_id` and `to_algo_cl_ord_id`, a 32-character sha256 hex, move to `mochi-exchange::ids` and are used for every plugin. Idempotency is the core's concern. Page sizes come from the manifest (`pages`).
- **Migration 019** only adds `exchange_plugins`. The accounts columns `master_uid` and `group_label` come with phase 4, which first reads them.
- **Package format.** A `.mochiplugin` file is one JSON object: `{format: 1, manifest: "<the manifest JSON text, signed byte for byte>", signature: "<minisign signature text>", publisher_key: "<minisign public key text>", executable: "<base64>"}`. The manifest carries `executable_sha256` and `target`. The format needs no archive dependency, and the browser uploads it as one file.
- **Official key.** It is the updater key from `crates/mochi-launcher/tauri.conf.json` (`plugins.updater.pubkey`, base64 of the minisign public key text), copied as a constant with a test that compares the two.
- **Approval phrase** for a third-party plugin: `TRUST <KEYID>`. `KEYID` is the minisign key id in 16 upper-case hex digits, so the owner has to read the fingerprint to type it.
- **"Exchanges" tab.** Settings has no tabs today, so this becomes an **Exchanges** card on the Settings page.
- **Neutral registry field names.** Renaming `venue_contract_value` and `venue_lot_size` to neutral names waits for phase 2, the first exchange that needs it. 1b only keys the registry by exchange.
- **Memory gate.** The gate counts mochi-server plus its plugin children, because that is the honest footprint. If the sum is over `GATE_MIB` (32), stop and report to the owner. Do not raise the limit.
- **Timeouts.**
  - `hello`: 10 s.
  - Every venue call: 30 s, longer than the OKX client's own HTTP timeout, so the plugin's own answer arrives first. A timeout is `VenueError::Unknown`.
  - Feed calls: 30 s. `history_bars`: 60 s with no progress event.
- **Transfer-permission warning.** It waits for phase 2. OKX's `perm` has no transfer permission (only `read_only`, `trade` and `withdraw`), so no 1b code path could show it.
- **Acting on capabilities.** The core starts acting on `native_protection` and `client_order_lookup_window_secs` with the first plugin that declares a limit (phase 2 or 5). In 1b they are declared and carried, and OKX declares no limits.
- **Idle shutdown.** It waits for the second exchange. Paper trading online always needs the OKX feed, so the OKX plugin always runs while online.
- **Restarts.** At most 5 within 10 minutes, with a backoff of 1, 2, 4, 8 and 16 s. After that the plugin's state is `crashed` until the owner retries.

## Review Focus

1. **A plugin dies with an order in flight.** The pending `place_order` must come back as `VenueError::Unknown`, never a rejection. After the restart the engine resolves it by lookup, and nothing is resent. Pinned in Task 3 (`crash_mid_call_is_unknown`) and Task 6 (`plugin_restart_resolves_unknown_order_by_lookup`).
2. **The server is killed hard.** Its plugin children must exit on their own, by reading EOF on stdin, so no orphaned process keeps trading. Pinned in Task 2 (`serve_returns_on_stdin_eof`) and Task 3 (`child_exits_when_link_dropped`, on a real child process).
3. **The package has been tampered with.** Changing one byte of the executable after install, or one byte of the manifest, must stop the plugin from starting. The Settings card shows the reason. Pinned in Task 4 (`tampered_executable_refused_at_start`, `tampered_manifest_refused`).
4. **The OKX plugin is not installed after an upgrade.** OKX accounts still list and their history still shows. Connect and trade return "Needs the OKX plugin", the paper live feed reports it, and the replay still runs. Pinned in Task 6 (`okx_accounts_list_without_plugin`) and Task 8 (`auto_install_failure_leaves_retry`).
5. **A credential or a signed request header leaks.** If a plugin writes one to stderr, the host's redaction must mask it before it reaches the log. Pinned in Task 3 (`stderr_masks_session_secrets`).

---

### Task 1: `mochi-plugin-protocol`

**Files:**
- Create: `crates/mochi-plugin-protocol/{Cargo.toml,src/lib.rs,src/venue.rs,src/messages.rs,src/manifest.rs}` and `crates/mochi-plugin-protocol/tests/wire.rs`.
- Modify: `crates/mochi-exchange/src/venue.rs`. The types and readers move out; the `VenueAdapter` trait and `BoxFuture` stay, plus `pub use mochi_plugin_protocol::venue::*`.
- Create: `crates/mochi-exchange/src/ids.rs`, holding `to_cl_ord_id` and `to_algo_cl_ord_id` moved from `mochi-okx/src/ids.rs`. `mochi-okx` re-exports them so nothing else changes.
- Create: `docs/plugin-protocol.schema.json`, generated.

**Interfaces:**
- Produces, in `mochi_plugin_protocol`:
  - `PROTOCOL_VERSION: u32 = 1`.
  - `venue::*`: every type now in `mochi-exchange/src/venue.rs` except the trait, with `Serialize` and `Deserialize`.
  - `VenueField` serializes as `{"null":true}`, `{"text":"…"}` or `{"scalar":"…"}`. An absent `Option` field is left out (`skip_serializing_if = "Option::is_none"`, `default`). That keeps all four states and the exact number text.
  - `messages::Request`, tagged `#[serde(tag = "method", content = "params", rename_all = "snake_case")]`, with these variants:
    - `Hello { protocol_version: u32 }`
    - `OpenSession { environment: Environment, credentials: BTreeMap<String, String> }`
    - `CloseSession { session: u64 }`
    - `Venue { session: u64, call: VenueCall }`
    - `FeedStart`, `FeedStop`
    - `Track { symbol }`, `Untrack { symbol }`
    - `Candles { symbol, timeframe: Timeframe, limit: usize }`
    - `ListInstruments { fresh: bool }`
    - `HistoryBars { symbol, start: i64, minutes: usize }`
  - `VenueCall` has one variant per `VenueAdapter` async method, with the same parameter names, tagged `#[serde(tag = "call", rename_all = "snake_case")]`.
  - `Envelope { id: u64, request: Request }`.
  - `Reply { id: u64, outcome: Outcome }`, where `Outcome` is `Ok(serde_json::Value)` or `Err(WireError)`.
  - `Event`, tagged `"event"`: `Quote(Quote)`, `FeedStatus(FeedStatus)`, `HistoryProgress { id: u64, minutes: usize }`.
  - `Line`, untagged: `Reply | Event`. That is what the plugin writes.
  - `WireError` is `Rejection { code, message, display, reject_kind: Option<RejectKind> }`, `Unknown { text }`, `Invalid { text }` or `Feed { text }`, and converts to and from `VenueError` with `From`. `Feed` carries a feed failure's exact text.
  - `manifest::Manifest`, with these fields:
    - identity: `id`, `name`, `version`, `protocol_version`
    - `environments: Vec<Environment>`
    - `credential_fields: Vec<CredentialField { name, label, secret: bool }>`
    - `capabilities: Capabilities`, holding `native_protection { stop_loss, take_profit, trailing }`, `key_permissions: bool`, `demo: bool` and `client_order_lookup_window_secs: Option<u64>`
    - `domains: Vec<String>`
    - `instrument_ids: InstrumentIdRule`
    - `pages: Pages { recent_fills, execution_history, positions_history }`
    - `feed: Option<FeedInfo { provider, history_page }>`
    - `executable_sha256: Option<String>` and `target: Option<String>`, which the package fills in and the plugin's `hello` answer leaves `None`
  - `InstrumentIdRule::apply(&self, symbol: &str) -> String`.
- Consumes: `mochi_domain::{OrderSide, Quote, FeedStatus, Candle, Timeframe, InstrumentSpecification, Environment}` with their existing serde.

Steps:
- [ ] **Write `tests/wire.rs`:**
  - `venue_field_round_trips_all_four_states`: absent, null, `""` and `"1.50"` as text, and `1.50` as a scalar, each survive `to_string` then `from_str`.
  - `scalar_keeps_number_text`: the scalar `"0.10000000000000001"` round-trips byte for byte.
  - `request_envelope_shape`: `Envelope{id:7, Request::Venue{session:1, call: VenueCall::GetOrder{symbol:"BTCUSDT", client_order_id:"abc"}}}` serializes to exactly `{"id":7,"method":"venue","params":{"session":1,"call":{"call":"get_order","symbol":"BTCUSDT","client_order_id":"abc"}}}`.
  - `wire_error_round_trips_venue_error`: all three `VenueError` variants.
  - `okx_rule_matches_adapter`: `apply` gives `BTC-USDT-SWAP` for `BTCUSDT`, `BTC-USD-SWAP` for `BTC-USD-SWAP`, `""` for `""`, and `PEPE-USDT-SWAP` for `PEPEUSDT`.
  - `schema_file_is_current`: the `schemars` schema for `Envelope`, `Line` and `Manifest` equals `docs/plugin-protocol.schema.json`. With `MOCHI_UPDATE_SCHEMA=1` the test writes the file instead.
- [ ] **Run** `cargo test -p mochi-plugin-protocol` and expect it to fail, since nothing exists yet.
- [ ] **Implement the crate and move the venue types.** Then run `cargo test --workspace`, which must still pass, and write the schema with `MOCHI_UPDATE_SCHEMA=1`.
- [ ] **Commit:** `Add the plugin protocol crate and move neutral venue types into it`.

### Task 2: The OKX plugin, `mochi-exchange-okx`

**Files:**
- Move: `crates/mochi-market/src/okx_public.rs` → `crates/mochi-okx/src/public.rs`, and `instrument_parse.rs` → `crates/mochi-okx/src/instrument_parse.rs`. Their tests move with them, including the server's `tests/live_feed.rs` cases that drive `OkxPublicFeed` directly; those go to `crates/mochi-okx/tests/public_feed.rs`. `mochi-market` keeps the replay, the tape and the news. Its `BoxFuture` alias goes to the module that still needs it.
- Create: `crates/mochi-exchange-okx/Cargo.toml`, which has a lib and a bin named `mochi-exchange-okx` and a `fake` feature that turns on `mochi-okx/fake`.
- Create: `crates/mochi-exchange-okx/src/lib.rs`, `crates/mochi-exchange-okx/src/main.rs` and `crates/mochi-exchange-okx/manifest.json`.
- Test: `crates/mochi-exchange-okx/tests/serve.rs`.

**Interfaces:**
- Produces:
  - `pub struct OkxPluginOptions`, with these fields:
    - `rest_base: String` and `ws_url: String`, defaulting to the public `REST_BASE` and `WS_URL`
    - `trade_transport: Option<Arc<dyn mochi_okx::Transport>>`
    - `feed_transport: Option<Arc<dyn mochi_okx::public::Transport>>`
  - `pub async fn serve<R: AsyncBufRead + Unpin + Send, W: AsyncWrite + Unpin + Send + 'static>(input: R, output: W, options: OkxPluginOptions)`. It returns when `input` reaches EOF, after closing every session and stopping the feed.
  - `pub fn manifest() -> Manifest`, parsed from `include_str!("../manifest.json")`.
  - The manifest's values:
    - `id: "okx"` and `name: "OKX"`
    - `credential_fields`: `api_key`, `secret_key` and `passphrase`, all secret
    - `capabilities`: `{native_protection all true, key_permissions true, demo true, client_order_lookup_window_secs null}`
    - `domains`: `["www.okx.com","ws.okx.com","wspap.okx.com"]`
    - `pages`: the `mochi-okx` constants that `OkxAdapter` returns today
    - `feed`: `{provider:"OKX public", history_page:100}`
- `main.rs` serves stdin and stdout with the default options. Built with `fake`, it reads `MOCHI_OKX_REST_BASE` and `MOCHI_OKX_WS_URL` to point at a fake.
- Requests are handled one at a time per session, in arrival order, so the engine's write ordering is kept. Feed calls and other sessions run concurrently.
- Quotes and status changes are written as `Event` lines as they arrive.

Steps:
- [ ] **Write `tests/serve.rs`.** Each test drives `serve` over a `tokio::io::duplex` against `mochi_okx::fake::FakeOkx`:
  - `hello_returns_manifest`.
  - `open_session_then_account_config`: the fake's uid and perms come back.
  - `place_order_rejection_keeps_okx_text`: the display is `OKX 51008: …`, byte for byte.
  - `lost_answer_is_unknown`: the fake drops the answer, and the reply is `WireError::Unknown`.
  - `quotes_stream_as_events`: `Track` a symbol, then the fake's ticker arrives as an `Event::Quote` line.
  - `history_bars_reports_progress`.
  - `serve_returns_on_stdin_eof`.
  - `credentials_never_echoed`: no line written ever contains the secret key or the passphrase.
- [ ] **Run** `cargo test -p mochi-exchange-okx` and expect it to fail.
- [ ] **Implement it,** and move the feed. `cargo test --workspace` must pass. Until Task 6 the server still uses the moved feed from its new path in `mochi-okx`.
- [ ] **Commit:** `Add the OKX plugin program and move the OKX public feed into mochi-okx`.

### Task 3: `mochi-plugin-host`: the link and `PluginVenue`

**Files:**
- Create: `crates/mochi-plugin-host/{Cargo.toml,src/lib.rs,src/link.rs,src/supervisor.rs,src/venue.rs}`.
- Create: `crates/mochi-plugin-host/src/bin/mochi-test-plugin.rs`. It is a scripted plugin for the real-process tests: it reads a scenario from its first argument, `echo`, `crash-on-call` or `hang`. It is never packaged.
- Test: `crates/mochi-plugin-host/tests/link.rs`.

**Interfaces:**
- Produces:
  - `enum PluginSource`, with two variants:
    - `Process { executable: PathBuf }`
    - `#[cfg(feature = "test-seams")] InProcess(Arc<dyn Fn(DuplexStream, DuplexStream) -> BoxFuture<'static, ()> + Send + Sync>)`
  - `struct PluginLink`:
    - `connect(source, redact: Arc<dyn Fn(&str) -> String + Send + Sync>) -> Result<(PluginLink, Manifest), HostError>`
    - `call(&self, request: Request, timeout: Duration) -> Result<Value, CallError>`
    - `call_with_progress(..., on_progress: &(dyn Fn(usize) + Send + Sync))`
    - `events(&self) -> broadcast::Receiver<Event>`
    - `add_secret(&self, Zeroizing<String>)`, which masks that text in stderr from then on
  - `enum CallError { Wire(WireError), TimedOut, Stopped }`.
  - `Supervisor::new(source, redact, policy: RestartPolicy) -> Supervisor`, with these methods:
    - `link(&self) -> Result<Arc<PluginLink>, HostError>`, which starts the plugin or restarts it with backoff
    - `state(&self) -> PluginState`
    - `on_restart(&self) -> watch::Receiver<u64>`, a generation counter
  - `RestartPolicy::default()` is 5 restarts within 10 minutes, with the backoff 1, 2, 4, 8 and 16 s.
  - `enum PluginState { Stopped, Starting, Running, Crashed { text } }`.
  - `PluginVenue::open(supervisor, manifest, environment, credentials: BTreeMap<String, Zeroizing<String>>) -> Result<PluginVenue, VenueError>` returns a type that implements `mochi_exchange::VenueAdapter`:
    - `name()` is the manifest name.
    - `instrument_id` uses `manifest.instrument_ids.apply`.
    - `client_order_id` and `client_algo_id` use `mochi_exchange::ids`.
    - The page sizes come from `manifest.pages`.
    - After a restart it reopens its session with the credentials it kept.
- Mapping rules:
  - `TimedOut` becomes `VenueError::Unknown("The {name} plugin did not answer in time")`.
  - `Stopped` becomes `VenueError::Unknown("The {name} plugin stopped")`.
  - Every call in flight when the child exits resolves as `Stopped`.
- Child process:
  - `kill_on_drop(true)`, piped stdio, and a cleared environment (see Global Constraints).
  - On Windows, the `CREATE_NO_WINDOW` creation flag.
  - Each stderr line passes through `redact` plus the session secrets, then goes to `tracing` at `info` under the target `plugin::<id>`.
  - A protocol major version that does not match fails `connect` with "The {name} plugin speaks protocol {n}; this MochiPrep needs {PROTOCOL_VERSION}".

Steps:
- [ ] **Write `tests/link.rs`:**
  - `handshake_reads_manifest`, using an in-process fake plugin written in the test.
  - `replies_matched_by_id_out_of_order`.
  - `timeout_is_unknown`.
  - `crash_mid_call_is_unknown`.
  - `wrong_protocol_refused`.
  - `stderr_masks_session_secrets`.
  - `restart_backoff_then_crashed`: a source that always dies reaches `Crashed` after 5 restarts. Run it under paused time (`tokio::time::pause`).
  - `plugin_venue_reopens_session_after_restart`.
  - `child_exits_when_link_dropped`: spawn `env!("CARGO_BIN_EXE_mochi-test-plugin")`, drop the link, and the process is gone within 5 s.
  - `child_env_is_cleared`: the `echo` scenario reports its environment, and it holds no `MOCHIPREP_` key.
- [ ] **Run** `cargo test -p mochi-plugin-host --features test-seams` and expect it to fail.
- [ ] **Implement it,** then run the tests again; they must pass.
- [ ] **Commit:** `Add the plugin host: link, supervisor and PluginVenue`.

### Task 4: Packages, signatures, installation and migration 019

**Files:**
- Create: `crates/mochi-plugin-host/src/package.rs` and `crates/mochi-plugin-host/src/install.rs`.
- Create: `crates/mochi-store/migrations/019_exchange_plugins.sql`, plus store functions in `crates/mochi-store/src/plugins.rs`.
- Create: `scripts/minisign.mjs`, a minisign Ed25519 signer and key generator built on `node:crypto`, using ed25519 over blake2b512 (the prehashed `ED` algorithm). Also `scripts/plugin-package.mjs` and their `*.test.mjs`.
- Test: `crates/mochi-plugin-host/tests/package.rs`, with fixtures in `crates/mochi-plugin-host/tests/fixtures/`. `signed-by-node.mochiplugin` and `node-key.pub` are written once by `scripts/minisign.mjs`; that fixture is the check that the Node signer and the Rust verifier agree.

**Interfaces:**
- Produces:
  - `OFFICIAL_KEY: &str`, the minisign public key text, so that base64 of it equals the updater pubkey.
  - `Package::parse(bytes) -> Result<Package, PackageError>`.
  - `Package::verify(&self, trusted: Trust) -> Result<VerifiedPackage, PackageError>`, where `Trust` is `Official` or `Publisher(key_text)`. It checks the signature over the manifest bytes, the executable's sha256 against `manifest.executable_sha256`, that `manifest.target` is this build's target (`env!("TARGET")` passed through a `build.rs`), and the protocol major version.
  - `VerifiedPackage { manifest, key_id: String /* 16 hex upper */, official: bool }`.
  - `Installer::new(plugins_dir)`, with these methods:
    - `install(&self, verified, bytes) -> Result<InstalledPlugin, PackageError>`, which writes `plugins/<id>/<version>/{plugin[.exe], manifest.json, manifest.json.minisig, publisher.pub}` and removes older versions of the same id
    - `installed(&self) -> Vec<InstalledPlugin>`
    - `verify_before_start(&self, &InstalledPlugin, trust) -> Result<PathBuf, PackageError>`, which re-reads and re-hashes the files
    - `remove(&self, id)`
  - Store: `exchange_plugins(id TEXT PRIMARY KEY, version TEXT NOT NULL, publisher_key TEXT NOT NULL, official INTEGER NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, approved_at INTEGER)`, with `store.upsert_plugin`, `store.plugins()` and `store.delete_plugin`.
  - A third-party plugin whose `publisher_key` differs from the stored key for that id is a new plugin and needs approval again.
- Node:
  - `node scripts/plugin-package.mjs --exe <path> --manifest crates/mochi-exchange-okx/manifest.json --target <triple> --out <file> (--sign-key <minisign secret file> | --tauri-sig <path>)`
  - `scripts/minisign.mjs` exports `generateKey()`, `sign(message, secret, trustedComment)` and `publicKeyText(pk, keyId)`.

Steps:
- [ ] **Write `tests/package.rs`:**
  - `node_signed_fixture_verifies`.
  - `official_key_matches_updater_key`: parse `tauri.conf.json`, base64-decode the pubkey, and it equals `OFFICIAL_KEY`.
  - `tampered_manifest_refused`.
  - `tampered_executable_refused_at_start`: install, flip one byte of the executable, and `verify_before_start` fails with "The plugin file does not match its signature".
  - `wrong_target_refused`.
  - `wrong_key_refused`.
  - `install_replaces_older_version`.
- [ ] **Write Node tests in `scripts/minisign.test.mjs`:** a signature verifies with `node:crypto`, and the key id is in the public key text. Also `scripts/plugin-package.test.mjs`: the package's sha256 field matches the executable.
- [ ] **Write a store test in `crates/mochi-store/tests/migrations.rs`:** migration 019 applies on an 018 database, and the account rows are unchanged.
- [ ] **Run them all,** and expect them to fail.
- [ ] **Implement it.** Then `cargo test --workspace` and `node --test "scripts/*.test.mjs"` must pass.
- [ ] **Commit:** `Verify, install and record signed plugin packages`.

### Task 5: One instrument registry per exchange

**Files:**
- Modify: `crates/mochi-domain/src/registry.rs`, adding `ExchangeInstruments`.
- Modify: the runtime holders of `Instruments`. `grep -rn "Instruments" crates/mochi-server/src` finds them.

**Interfaces:**
- Produces: `ExchangeInstruments`, with these methods:
  - `with_okx_defaults()`: OKX holds `Instruments::with_defaults()`, the same as today.
  - `for_exchange(&self, &ExchangeId) -> Option<&Instruments>`
  - `for_exchange_mut(&mut self, &ExchangeId) -> &mut Instruments`, which creates an empty registry for a new exchange
  - `okx(&self) -> &Instruments`
- Paper trading, the replay and `DEFAULT_SYMBOLS` keep reading `okx()`. A live account's contract check reads its own exchange's registry.
- Nothing serialized changes.

Steps:
- [ ] **Write tests in `registry.rs`:**
  - `okx_registry_is_todays_defaults`.
  - `other_exchange_starts_empty`.
  - `registering_on_one_exchange_leaves_others`.
- [ ] **Run them,** and expect them to fail.
- [ ] **Implement it.** `cargo test --workspace` must pass, with the golden API tests unchanged.
- [ ] **Commit:** `Keep one instrument registry per exchange`.

### Task 6: The server runs OKX through the plugin

**Files:**
- Create: `crates/mochi-server/src/runtime/plugins.rs`. It holds `ExchangePlugins`: one `Supervisor` per installed and enabled exchange, started lazily, plus the `PluginSource` overrides from `RuntimeOptions`.
- Create: `crates/mochi-server/src/runtime/plugin_feed.rs`, where `PluginFeed` implements `LiveFeed` over the OKX plugin's link. It turns `Event::Quote` and `Event::FeedStatus` into the existing `live_quotes` and `live_statuses` channels.
- Modify the runtime:
  - `runtime/execution.rs`: `OkxOptions`, `okx_venue` and `attach_okx_for_test` are replaced by plugin sessions.
  - `runtime/exchange.rs`: `connect_okx` becomes `connect_exchange(exchange, environment, fields)`, and the OKX route passes OKX's three fields.
  - `runtime/live_feed.rs` and `runtime/mod.rs`: `with_live_feed`, and `RuntimeOptions.plugin_sources` (only with `test-seams`).
  - `runtime/replay_data.rs`: `BARS_PER_REQUEST` comes from the manifest's `feed.history_page`.
- Modify `main.rs`: no `OkxPublicFeed`; the live feed is a `PluginFeed`, an `OfflineFeed`, or `NeedsPluginFeed`.
- Modify the remaining callers:
  - `operation_log.rs`: `iso_string` moves to `mochi-domain`.
  - `routes/later.rs`: `to_inst_id` goes through the account's manifest rule.
- Modify `Cargo.toml`:
  - Drop `mochi-okx` from the normal dependencies.
  - Add `mochi-plugin-host` and `mochi-plugin-protocol`.
  - Add the dev-dependency `mochi-exchange-okx = { features = ["fake"] }`.
  - `test-seams` turns on `mochi-plugin-host/test-seams`.
- Modify the tests that build OKX: `tests/okx_runtime.rs`, `tests/okx_trading.rs` and `tests/live_feed.rs`. Their world setup registers `PluginSource::InProcess` running `mochi_exchange_okx::serve` against the same `FakeOkx`. The test bodies stay as they are.

**Interfaces:**
- Consumes: `Supervisor`, `PluginVenue` and `PluginLink` from Task 3; `Installer` and `Trust` from Task 4; `ExchangeInstruments` from Task 5; `serve` from Task 2.
- Produces:
  - `ExchangePlugins::venue(&self, exchange: &ExchangeId) -> Result<(Arc<Supervisor>, Manifest), ApiError>`, where "Needs the {NAME} plugin" applies when it is not installed.
  - `ExchangePlugins::state(&ExchangeId) -> PluginStatus`, used by Task 7.
- Texts:
  - An exchange with an account but no installed plugin: `Needs the {name} plugin. Install it in Settings > Exchanges.` `{name}` is `OKX` for `okx` and the upper-cased id otherwise.
  - That replaces 1a's "No exchange support installed for …".
  - The live feed status `detail`, when OKX's plugin is missing: `Install the OKX plugin for live market data`.

Steps:
- [ ] **Change the test setup first.** Then run `cargo test -p mochi-server`; it fails to compile until the runtime takes `plugin_sources`.
- [ ] **Add tests in `tests/okx_runtime.rs`:**
  - `plugin_restart_resolves_unknown_order_by_lookup`: the fake drops the place-order answer, and the plugin source panics once on that call. After the restart, the order is found by its client id and not placed twice; check that the fake saw one placement.
  - `okx_accounts_list_without_plugin`: an OKX row with no plugin source. The account list and history work, connect returns the "Needs the OKX plugin" text, and the replay still ticks.
- [ ] **Implement it.** `cargo test --workspace` must pass, and `cargo tree -p mochi-server -e normal | grep mochi-okx` must print nothing.
- [ ] **Run clippy and fmt:** `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`.
- [ ] **Commit:** `Run OKX trading and market data through the OKX plugin`.

### Task 7: Plugin API, lifecycle and approval

**Files:**
- Create: `crates/mochi-server/src/routes/plugins.rs`, plus `runtime/plugins.rs` additions and `crates/mochi-server/tests/plugin_routes.rs`.
- Modify: `crates/mochi-server/src/runtime/exchange.rs`, adding `ExchangeStatus.plugin` and the state of the exchange's plugin.

**Interfaces:**
- All routes sit behind the existing auth, under `/api/exchange-plugins`:
  - `GET /api/exchange-plugins` returns:
    ```
    {installed: [{id, name, version, official, keyId, state: "stopped"|"starting"|"running"|"crashed"|"invalid", problem?}],
     needed: [id], catalog: {available: [{id, name, version}], error?}}
    ```
    `needed` lists exchanges that have accounts but no installed plugin. `catalog` comes from Task 8, and is `{available: []}` until then.
  - `POST /api/exchange-plugins/upload`: the body is the package bytes, `application/octet-stream`, at most 64 MiB.
    - An official package installs at once, with `{installed: {...}}`.
    - A third-party package is held in memory for 10 minutes, with `{pending: {token, id, name, version, keyId, domains}}`.
  - `POST /api/exchange-plugins/approve {token, confirmation}`: `confirmation` must be exactly `TRUST <KEYID>`, or it fails with 400 `Type exactly: TRUST <KEYID>`.
  - `DELETE /api/exchange-plugins/{id}`: first disarms and disconnects every account of that exchange, then deletes the files and the row. Account rows and history stay.
  - `POST /api/exchange-plugins/{id}/retry`: clears `crashed` and starts it again.

Steps:
- [ ] **Write `tests/plugin_routes.rs`:**
  - `official_upload_installs`, using a package signed with a test key that `test-seams` lets the test set as official.
  - `third_party_needs_typed_trust`: wrong phrase is 400; right phrase installs; the store records the key.
  - `changed_key_needs_new_approval`.
  - `remove_disarms_and_disconnects_first`.
  - `crashed_then_retry`.
  - `upload_over_limit_413`.
- [ ] **Run them,** and expect them to fail.
- [ ] **Implement it,** then run the tests again; they must pass.
- [ ] **Commit:** `Add the exchange plugin API: install, approve, remove, retry`.

### Task 8: The official catalog and installing OKX on upgrade

**Files:**
- Create: `crates/mochi-server/src/runtime/catalog.rs` and `crates/mochi-server/tests/plugin_catalog.rs`.
- Modify: `runtime/mod.rs`, so that startup calls the auto-install once the store is open.

**Interfaces:**
- Catalog URL: `https://github.com/rinnyanneko/MochiPrep/releases/latest/download/plugins.json`, with its signature at `…/plugins.json.minisig`. `RuntimeOptions` can override it under `test-seams`.
- `plugins.json` is `{format: 1, plugins: [{id, name, version, protocol_version, targets: {"<triple>": {url, sha256}}}]}`.
- The catalog's signature must verify with `OFFICIAL_KEY`. Only `https://` URLs are fetched. The downloaded package is verified as `Trust::Official`, and its sha256 must equal the catalog's.
- The auto-install runs only if all of these hold:
  - the store has an OKX account;
  - no `okx` plugin is installed;
  - the server is not offline.
- On failure, the `okx` plugin state is `Missing { problem }`. `GET /api/exchange-plugins` shows the problem, and installing from the catalog is the retry.
- `POST /api/exchange-plugins/install {id}` installs from the catalog.

Steps:
- [ ] **Write `tests/plugin_catalog.rs`** against a local HTTP fixture:
  - `auto_install_when_okx_accounts_exist`.
  - `no_auto_install_without_okx_accounts`.
  - `no_auto_install_offline`.
  - `unsigned_catalog_refused`.
  - `catalog_hash_mismatch_refused`.
  - `auto_install_failure_leaves_retry`.
- [ ] **Run them,** and expect them to fail.
- [ ] **Implement it,** then run the tests again; they must pass.
- [ ] **Commit:** `Install the official OKX plugin on upgrade from the signed catalog`.

### Task 9: The Exchanges card in Settings

**Files:**
- Create: `apps/web/src/components/ExchangesCard.tsx` and its test.
- Modify:
  - `apps/web/src/pages/Settings.tsx`
  - `apps/web/src/lib/api.ts`
  - `apps/web/src/components/ExchangeCard.tsx`, which shows the "Needs the OKX plugin" notice and hides connect
  - `packages/shared`, for the API types

**Interfaces:**
- Consumes: the Task 7 and Task 8 routes.
- Fixed copy:
  - **Third-party warning**, shown before the phrase input: "This plugin is not made by MochiPrep. It receives your API key for this exchange and can place any order with it, and it could misreport positions or key permissions. MochiPrep's risk checks only cover orders placed through MochiPrep, and MochiPrep cannot limit which sites it connects to. Only use plugins you trust, with a sub-account that cannot withdraw and holds limited funds."
  - **Missing plugin with positions:** "Positions on {name} cannot be closed through MochiPrep until the plugin is installed. Stop-loss and take-profit orders already on {name} still work. Close positions on the {name} website if needed."

Steps:
- [ ] **Write `ExchangesCard.test.tsx`:**
  - It lists installed plugins and their state.
  - Approve stays disabled until the phrase matches exactly.
  - The needs-plugin notice shows the closing-impossible text.
- [ ] **Run** `pnpm test` and expect it to fail.
- [ ] **Implement it.** Then `pnpm test`, `pnpm typecheck` and `pnpm build` must pass.
- [ ] **Commit:** `Add the Exchanges card to Settings`.

### Task 10: Release, CI, dev and the memory gate

**Files:**
- Modify:
  - `.github/workflows/build.yml`: build `-p mochi-exchange-okx` for each target and package it unsigned as an artifact. With `sign-updater`, sign the manifest with `pnpm tauri signer sign` and upload `okx-<triple>.mochiplugin` to the draft.
  - `.github/workflows/release.yml`: a `plugins` job after `build` writes `plugins.json` with `scripts/plugins-catalog.mjs`, signs it, and uploads both files.
- Create: `scripts/plugins-catalog.mjs` and its test.
- Modify:
  - `scripts/measure-memory.mjs`: new `--plugin <package>` flag. It signs the package with a fresh key through `minisign.mjs`, uploads it and approves it through the API. It reports `backend`, `plugins` and `total`, and the gate is checked on `total`.
  - `scripts/dev.mjs`: before starting, it builds the OKX plugin and installs it into the dev data directory as third-party, using a dev key kept in `target/dev-plugin-key`. The approval goes through the same API call.

**Steps:**
- [ ] **Write the tests:**
  - `scripts/plugins-catalog.test.mjs`: every target's URL and sha256 is listed, and a missing target fails.
  - `scripts/measure-memory.test.mjs`: total is backend plus plugins, and the gate uses total.
- [ ] **Run** `node --test "scripts/*.test.mjs"` and expect it to fail, then implement until it passes.
- [ ] **Measure locally.** Build the server and plugin in release, then run `node scripts/measure-memory.mjs --binary target/release/mochi-server.exe --plugin <okx package> --port 8987 --gate`. If `total` is over 32 MiB, stop and report the numbers to the owner.
- [ ] **Commit:** `Build, sign and publish exchange plugins; measure them in the memory gate`.

### Task 11: Docs and final verification

**Files:**
- Rename `docs/OKX_TRADING.md` to `docs/EXCHANGES.md`. Its general part covers plugins, official and third-party trust, the approval phrase, a missing or crashed plugin, and closing positions on the exchange website. An "OKX" appendix holds today's OKX text and its UNCONFIRMED list.
- Add `docs/PLUGIN_PROTOCOL.md`, which explains the messages, points at `docs/plugin-protocol.schema.json`, and shows how a third-party author signs with minisign.
- Update AGENTS.md and ARCHITECTURE.md:
  - the layout gains the new crates;
  - "Contract specs come from the account's exchange, never from guesses";
  - the OKX credential rule now covers plugin credentials, sent over stdin only;
  - the path change `docs/OKX_TRADING.md` → `docs/EXCHANGES.md`.
- Update the README links and API_KEYS.md links.

**Steps:**
- [ ] **Run the full check:**
  - `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`
  - `pnpm build`, `pnpm typecheck` and `pnpm test`
  - `pnpm test:e2e`, offline, which needs no plugin; copy the binary into the worktree's `target/release` first
  - `node --test "scripts/*.test.mjs"`
  - the memory gate with the plugin
- [ ] **Search for leftover links:** `grep -rn "OKX_TRADING" --include=*.md --include=*.ts --include=*.tsx --include=*.rs .` must print nothing.
- [ ] **Commit:** `Document exchange plugins and the plugin protocol`.
