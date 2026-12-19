# Chat plugins, phase 2: integration protocol and host — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** MochiPrep can install, approve, configure, run and remove a signed integration plugin, and send its notification cards to the places that plugin offers.

**Architecture:** The wire types live in a new `integration` module of `mochi-plugin-protocol`. `mochi-plugin-host`'s package, installer, link and supervisor become generic over a protocol, with type aliases keeping every exchange name and call site as it is. In the server, a new `runtime/integrations/` module owns the records, the sealed config and one keeper task per running plugin; the keeper alone talks to the plugin, so nothing is delivered before it is configured.

**Tech Stack:** Rust (tokio, serde, schemars, axum, rusqlite), React + vitest.

**Spec:** `docs/superpowers/specs/2026-12-17-chat-integration-plugins-design.md`

**Phases, in the order the owner chose on 2026-12-19:** 2 protocol and host (this plan), 3 command table, 4 Discord plugin, 5 Telegram plugin. No real bot exists until phase 4: this phase is proved with test plugins.

## Deviations from the spec, on purpose

1. **Only what this phase enforces is on the wire.** The spec's `command` and `confirm` events, `respond` method, `features`, and every scope but `notify` arrive in phase 3 together with the code that enforces them. A manifest asking for an unknown scope is refused, so the owner is never asked to grant something that does nothing. The guide says protocol 1 may still change until the first official plugin ships.
2. **A destination says which deliveries it offers** (`on`, `ping`) instead of the core inferring them from `features`. This covers the spec's case of a platform with no silent messages.
3. **A plugin's ping list is the whitelisted users marked `ping`.** Sharing the Discord list with the built-in webhook is decided in phase 4, when a plugin id stands for a platform.
4. **The official catalog (`integrations.json`) and release workflow move to phase 4**, when there is an official package to list.
5. **Official packages are also approved once**, because the spec wants the owner to see the scopes. They need a click, not the typed `TRUST <KEYID>`.
6. **Records use a separate `integration_plugins` table** (the spec let the builder choose).

## Global Constraints

- Every plugin start is signature- and hash-verified, with trust from the owner's record; nothing else may start a plugin.
- Existing exchange plugins, packages, manifests, `docs/plugin-protocol.schema.json`, `/api/exchange-plugins` answers and exchange tests stay unchanged.
- Integration protocol version starts at 1, separate from `PROTOCOL_VERSION`.
- Config values reach the plugin only over stdin in `configure`. Secrets never appear in logs, errors, API answers, `{:?}`, the command line or the environment. With a master password set they are stored only sealed.
- Every text from a plugin passes `PluginLink::mask` and is truncated before it is saved, logged or shown.
- Ids are one namespace across kinds. `okx`, `bybit` and `binance` are always refused as integration ids.
- Plugin files: `plugins/<id>/<version>/`, as for exchanges. Restart policy: `RestartPolicy::default()`. No idle shutdown.
- Limits: 50 whitelisted users, 50 chats, 50 destinations; user ids 1 to 20 decimal digits; chat and destination ids 1 to 64 printable ASCII characters without spaces; labels and destination names 64 characters; a config value 4096 characters, no control characters; 64 queued deliveries per plugin.
- Timeouts: `hello` 10 s, `configure` 30 s, `destinations` 30 s, `deliver` 30 s, `shutdown` 5 s.
- The approval prompt says: "This plugin runs as you, with no sandbox. It can read everything MochiPrep stores on this computer, including keys not sealed by a master password."
- New interface text goes through `t`/`msg`, with entries in `zh-Hant`, `zh-Hans` and `ja`. Backend text stays English.
- Before the PR: CodeRabbit CLI against `dev`, fix valid findings; `gh auth status` shows `rinnyanneko`; PR targets `dev`; do not merge.
- Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. The plugin crashes and restarts: it is configured again before anything is delivered → Task 8, `configured_again_after_a_crash`.
2. The plugin's bot token appears in its own error or status text: the owner sees `***` → Task 8, `a_secret_in_a_status_is_masked`.
3. A replaced or removed plugin's late status or destinations do not overwrite its successor's → Task 8, `a_late_status_from_a_replaced_plugin_is_ignored`.
4. The master password is locked at start, then unlocked: the plugin starts by itself, and turning the password off keeps its config → Task 7, `config_survives_every_vault_change`; Task 8, `starts_after_unlock`.
5. A hung plugin delays neither the built-in Discord, Telegram and desktop notifications nor the runtime → Task 9, `a_hung_plugin_delays_nothing_else`.

---

### Task 1: The integration protocol types

**Files:**
- Create: `crates/mochi-plugin-protocol/src/integration.rs`, `crates/mochi-plugin-protocol/tests/integration_wire.rs`, `docs/integration-protocol.schema.json` (generated)
- Modify: `crates/mochi-plugin-protocol/src/lib.rs`, `crates/mochi-plugin-protocol/src/messages.rs`

**Interfaces:**
- `messages.rs`: make the shared frames generic with defaults, so exchange code is unchanged: `Envelope<R = Request>`, `Reply<E = WireError>`, `Outcome<E = WireError>`, `Line<V = Event, E = WireError>`. Keep the custom `Line` decoding (an `event` key decides).
- `integration.rs` produces, all `pub`:

```rust
pub const INTEGRATION_PROTOCOL_VERSION: u32 = 1;

/// Always written, so neither kind of manifest can be read as the other.
pub enum IntegrationKind { Integration }            // "integration"
pub enum Scope { Notify }                           // snake_case, Ord
pub struct ConfigField { name: String, label: String, secret: bool }

#[serde(deny_unknown_fields)]
pub struct IntegrationManifest {
    kind: IntegrationKind, id: String, name: String, version: String, protocol_version: u32,
    config_fields: Vec<ConfigField>, domains: Vec<String>, scopes: BTreeSet<Scope>,
    executable_sha256: Option<String>, target: Option<String>,   // as in Manifest
}

#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum IntegrationRequest {
    Hello { protocol_version: u32 },
    Configure { config: BTreeMap<String, String>, users: Vec<String>, chats: Vec<String> },
    Destinations,
    Deliver { destination: String, delivery: CardDelivery, users: Vec<String>, card: Card },
    Shutdown,
}
pub enum CardDelivery { On, Ping }                  // lowercase
pub struct Card { color: u32, mark: String, title: String, fields: Vec<CardField>,
                  note: Option<String>, at_ms: i64 }
pub struct CardField { name: String, value: String }
pub struct Destination { id: String, name: String, private: bool, deliveries: BTreeSet<CardDelivery> }

#[serde(tag = "event", rename_all = "snake_case")]
pub enum IntegrationEvent { Status { state: ConnectionState, reason: Option<String> } }
pub enum ConnectionState { Connected, Reconnecting, Refused }   // snake_case

#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IntegrationError {
    Refused { text: String },   // the platform said no
    Unknown { text: String },   // it may or may not have been sent
    Invalid { text: String },   // the plugin could not use the request
}
```

`Configure` gets a hand-written `Debug` (or the enum does) that prints field names only.

- [ ] **Step 1: Write the failing tests** in `tests/integration_wire.rs`

```rust
#[test] fn deliver_round_trips() {
    // {"id":4,"method":"deliver","params":{"destination":"dm:1","delivery":"ping","users":["1"],"card":{...}}}
    // decodes, and encodes back to an equal serde_json::Value
}
#[test] fn an_unknown_scope_is_refused() {
    // scopes ["notify","withdraw"] -> Err whose text contains "withdraw"
}
#[test] fn neither_kind_reads_as_the_other() {
    // the integration manifest fails as Manifest; the OKX manifest fails as IntegrationManifest
}
#[test] fn configure_debug_hides_values() {
    // format!("{request:?}") contains "token" and not "hunter2-secret"
}
#[test] fn an_event_line_is_an_event() {
    // {"event":"status","state":"refused","reason":"bad token"} -> Line::Event
}
#[test] fn integration_schema_file_is_current() {
    // as schema_file_is_current, keys "envelope", "line", "manifest",
    // path docs/integration-protocol.schema.json, MOCHI_UPDATE_SCHEMA=1 rewrites it
}
```

- [ ] **Step 2:** Run `cargo test -p mochi-plugin-protocol`. Expected: does not compile, no `integration` module.
- [ ] **Step 3:** Implement the types, then generate the schema: `MOCHI_UPDATE_SCHEMA=1 cargo test -p mochi-plugin-protocol integration_schema`.
- [ ] **Step 4:** Run `cargo test -p mochi-plugin-protocol` and `git diff --exit-code docs/plugin-protocol.schema.json`. Expected: all pass, and the exchange schema has no diff (if generics rename a schema definition, pin it with `#[schemars(rename = …)]`).
- [ ] **Step 5:** Commit: `Add the integration plugin protocol types`.

---

### Task 2: Packages and installs of either kind

**Files:**
- Modify: `crates/mochi-plugin-host/src/package.rs`, `install.rs`, `lib.rs`
- Test: `crates/mochi-plugin-host/tests/package.rs`

**Interfaces:**
- Consumes: `IntegrationManifest`, `INTEGRATION_PROTOCOL_VERSION` (Task 1).
- Produces:

```rust
pub enum PluginKind { Exchange, Integration }

pub trait PackagedManifest: DeserializeOwned + Clone + PartialEq + Eq + fmt::Debug + Send + Sync + 'static {
    const KIND: PluginKind;
    const PROTOCOL: u32;
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn version(&self) -> &str;
    fn protocol_version(&self) -> u32;
    fn executable_sha256(&self) -> Option<&str>;
    fn target(&self) -> Option<&str>;
}

pub struct PackageOf<M>;         pub type Package = PackageOf<Manifest>;
pub struct VerifiedPackageOf<M>; pub type VerifiedPackage = VerifiedPackageOf<Manifest>;
pub struct InstalledPluginOf<M>; pub type InstalledPlugin = InstalledPluginOf<Manifest>;
pub struct InstallerOf<M>;       pub type Installer = InstallerOf<Manifest>;
pub type IntegrationPackage = PackageOf<IntegrationManifest>;       // and the same for the other three
pub const RESERVED_IDS: &[&str] = &["okx", "bybit", "binance"];
PackageError::WrongKind(PluginKind)
```

Aliases rather than default type parameters, because a default is not used in expressions such as `Package::parse(..)`. `parse_manifest` reads the raw `kind` first: absent is `Exchange`, `"integration"` is `Integration`, anything else is `InvalidManifest`. `WrongKind(found)` texts:
- `Integration`: "This is an integration plugin. Install it in Settings > Integrations."
- `Exchange`: "This is an exchange plugin. Install it in Settings > Exchanges."

`installed()` skips a `WrongKind` folder silently: both kinds share `plugins/`. An `IntegrationManifest` with a reserved id is `InvalidManifest`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn an_integration_package_installs_and_verifies_before_start() {}   // signed by TestKey; verify_before_start Ok
#[test] fn each_installer_refuses_the_other_kind() {}       // both directions, WrongKind and the exact texts
#[test] fn an_installer_lists_only_its_own_kind() {}        // one of each in the same folder
#[test] fn an_integration_cannot_take_an_exchange_id() {}   // "okx" -> InvalidManifest
#[test] fn a_changed_integration_executable_is_refused() {} // one byte changed -> ExecutableMismatch
#[test] fn an_integration_checks_its_own_protocol_version() {} // 2 -> WrongProtocol { found: 2, expected: 1 }
```

- [ ] **Step 2:** Run `cargo test -p mochi-plugin-host --test package`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-plugin-host` and `cargo check -p mochi-server --all-targets`. Expected: pass, with no edit to any existing test or to `mochi-server`.
- [ ] **Step 5:** Commit: `Let the plugin installer handle integration packages`.

---

### Task 3: A link and supervisor for either protocol

**Files:**
- Modify: `crates/mochi-plugin-host/src/link.rs`, `supervisor.rs`, `lib.rs`, `src/bin/mochi-test-plugin.rs`
- Test: create `crates/mochi-plugin-host/tests/integration_link.rs`

**Interfaces:**
- Produces:

```rust
pub trait Protocol: Send + Sync + 'static {
    type Manifest: PackagedManifest;
    type Request: Serialize + Send;
    type Event: DeserializeOwned + Clone + Send;
    type Error: DeserializeOwned + Clone + fmt::Debug + PartialEq + Eq + Send;
    /// Reserved once per request line, so a secret is not left behind in a buffer that grew.
    const REQUEST_CAPACITY: usize;                   // exchange 4 KiB, integration 1 MiB
    fn hello() -> Self::Request;
    fn scrub(request: &mut Self::Request);           // OpenSession credentials; Configure config
    fn progress(event: &Self::Event) -> Option<(u64, usize)>;   // integration: None
    fn unreadable(text: String) -> Self::Error;      // Unknown { text }
    fn invalid(text: String) -> Self::Error;         // Invalid { text }
    fn error_text(error: &Self::Error) -> String;
}
pub struct ExchangeProtocol;  pub struct IntegrationProtocol;

pub struct LinkOf<P>;        pub type PluginLink = LinkOf<ExchangeProtocol>;        pub type IntegrationLink
pub enum SourceOf<P>;        pub type PluginSource = SourceOf<ExchangeProtocol>;    pub type IntegrationSource
pub struct SupervisorOf<P>;  pub type Supervisor = SupervisorOf<ExchangeProtocol>;  pub type IntegrationSupervisor
pub enum CallErrorOf<E>;     pub type CallError = CallErrorOf<WireError>;           pub type IntegrationCallError
```

1 MiB holds the largest allowed `configure` (the Global Constraints' limits) with room to spare; reserve it only for `Configure`, and 4 KiB for other integration requests. `HostError::Protocol` gains `needed: u32` for its text. `mochi-test-plugin` gains a scenario `integration`: integration manifest, then echoes `configure` to stderr and answers every request with `null`.

- [ ] **Step 1: Write the failing tests** (real process and in-process)

```rust
#[tokio::test] async fn an_integration_answers_hello_and_calls() {}
#[tokio::test] async fn its_config_secrets_are_masked_in_its_log() {}   // add_secret + `integration` scenario; log has ***, not the secret
#[tokio::test] async fn its_events_reach_a_subscriber() {}
#[tokio::test] async fn a_wrong_protocol_version_is_refused() {}
#[tokio::test(start_paused = true)] async fn an_integration_supervisor_restarts_then_crashes() {}  // 5 restarts, then Crashed
```

- [ ] **Step 2:** Run `cargo test -p mochi-plugin-host --test integration_link`. Expected: does not compile.
- [ ] **Step 3:** Implement. No behaviour of the exchange side changes.
- [ ] **Step 4:** Run `cargo test -p mochi-plugin-host` and `cargo check --workspace --exclude mochi-launcher --all-targets`. Expected: pass, with no edit to `tests/link.rs`.
- [ ] **Step 5:** Commit: `Run integration plugins over the plugin link`.

---

### Task 4: The plugin side: an `Integration` trait and serve loop

**Files:**
- Create: `crates/mochi-plugin-sdk/src/integration.rs`
- Modify: `crates/mochi-plugin-sdk/src/lib.rs`, `serve.rs` (share `Output`), `test_support.rs` (make `PluginPipe` generic, alias kept)

**Interfaces:**
- Produces:

```rust
pub struct Settings { pub config: BTreeMap<String, Zeroizing<String>>, pub users: Vec<String>, pub chats: Vec<String> }
pub struct StatusSender;   // Clone; fn send(&self, ConnectionState, Option<String>)

pub trait Integration: Send + Sync + 'static {
    const PROGRAM: &'static str;
    fn manifest() -> IntegrationManifest;
    /// Called again whenever the owner changes something; replaces the earlier settings.
    fn configure(&self, settings: Settings, status: StatusSender) -> impl Future<Output = Result<(), IntegrationError>> + Send;
    fn destinations(&self) -> impl Future<Output = Result<Vec<Destination>, IntegrationError>> + Send;
    fn deliver(&self, destination: String, delivery: CardDelivery, users: Vec<String>, card: Card) -> impl Future<Output = Result<(), IntegrationError>> + Send;
    fn shutdown(&self) -> impl Future<Output = ()> + Send;
}
pub async fn serve_integration<I, R, W>(input: R, output: W, integration: I);
```

`configure` calls run one at a time in order; others run concurrently. `shutdown` answers, then `serve_integration` returns; the end of stdin also calls `Integration::shutdown`. An unreadable request logs a fixed text, never the line.

- [ ] **Step 1: Write the failing tests** (in the module, over in-memory pipes, with a recording `Integration`)

```rust
#[tokio::test] async fn a_second_configure_waits_for_the_first() {}
#[tokio::test] async fn a_slow_delivery_does_not_hold_up_another() {}
#[tokio::test] async fn a_status_is_sent_as_an_event() {}
#[tokio::test] async fn shutdown_answers_then_ends() {}
#[tokio::test] async fn the_end_of_input_shuts_down() {}
#[tokio::test] async fn an_unreadable_request_is_answered_without_echoing_it() {}  // reply is Invalid, text lacks the secret in the line
```

- [ ] **Step 2:** Run `cargo test -p mochi-plugin-sdk --features test-support integration`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-plugin-sdk --all-features` and the three exchange plugins' tests. Expected: pass.
- [ ] **Step 5:** Commit: `Add the integration serve loop to the plugin SDK`.

---

### Task 5: Records and config in the store

**Files:**
- Create: `crates/mochi-store/migrations/025_integration_plugins.sql`, `crates/mochi-store/src/integrations.rs`
- Modify: `crates/mochi-store/src/lib.rs` (migration, exports), `plugins.rs` (make `key_line` comparison reusable), `vault.rs` (`delete_vault` also clears the sealed configs)

**Interfaces:**
- Migration:

```sql
CREATE TABLE integration_plugins (
  id TEXT PRIMARY KEY, version TEXT NOT NULL, publisher_key TEXT NOT NULL,
  official INTEGER NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
  approved_at INTEGER,
  scopes TEXT NOT NULL DEFAULT '[]',        -- granted, JSON
  access TEXT NOT NULL DEFAULT '{}',        -- whitelist and chats, JSON
  destinations TEXT NOT NULL DEFAULT '[]'   -- last reported, so routing shows while it is stopped
);
CREATE TABLE integration_configs (id TEXT PRIMARY KEY, config TEXT NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE sealed_integration_configs (id TEXT PRIMARY KEY, sealed TEXT NOT NULL, updated_at INTEGER NOT NULL);
```

- Rust:

```rust
pub struct IntegrationRecord { id, version, publisher_key: String, official, enabled: bool, approved_at: Option<i64>, scopes: Vec<String> }
pub struct IntegrationUser { id: String, label: String, ping: bool }
pub struct IntegrationChat { id: String, label: String }
pub struct IntegrationAccess { users: Vec<IntegrationUser>, chats: Vec<IntegrationChat> }   // both #[serde(default)]
pub fn integrations(&Connection) -> Result<Vec<IntegrationRecord>, StoreError>;
pub fn upsert_integration(&Connection, &IntegrationRecord) -> Result<(), StoreError>;   // keeps access and destinations only for the same key line
pub fn delete_integration(&Connection, id: &str) -> Result<(), StoreError>;             // record and both config rows, atomically
pub fn integration_access / set_integration_access / integration_destinations / set_integration_destinations
pub fn integration_configs(&Connection) -> Result<Vec<(String, String)>, StoreError>;
pub fn sealed_integration_configs(&Connection) -> Result<Vec<(String, String)>, StoreError>;
pub fn saved_integration_config_ids(&Connection) -> Result<Vec<String>, StoreError>;
pub fn save_integration_config / save_sealed_integration_config   // the sealed one deletes the plaintext row
```

- [ ] **Step 1: Write the failing tests** in `integrations.rs`

```rust
#[test] fn a_new_key_drops_the_old_whitelist_and_config() {}
#[test] fn the_same_key_keeps_the_whitelist_and_config() {}      // comment line changed, key line equal
#[test] fn sealing_a_config_removes_its_plaintext() {}
#[test] fn deleting_an_integration_removes_every_row() {}
#[test] fn deleting_the_vault_removes_sealed_configs() {}
```

A package signed by another key is another publisher, so it must not receive the earlier publisher's bot token.

- [ ] **Step 2:** Run `cargo test -p mochi-store integration`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-store`. Expected: pass.
- [ ] **Step 5:** Commit: `Store integration plugins and their config`.

---

### Task 6: Install, approve, enable and remove

**Files:**
- Create: `crates/mochi-server/src/runtime/integrations/mod.rs` (state, views), `integrations/manage.rs` (the owner's changes), `crates/mochi-server/src/routes/integrations.rs`, `crates/mochi-server/tests/integrations.rs`
- Modify: `runtime/mod.rs`, `runtime/plugins.rs` (share the pending-upload store; refuse an id an integration holds), `routes/mod.rs`, `auth.rs` (the upload limit covers the second upload path), `validate.rs`, `crates/mochi-domain/src/server.rs` (`Topic::Integrations`)

**Interfaces:**
- Routes:

| route | body | answer |
| --- | --- | --- |
| `GET /api/integrations` | | `IntegrationListView { installed: Vec<IntegrationView>, locked: bool }` |
| `POST /api/integrations/upload` | package | `{installed}` or `{pending}` |
| `POST /api/integrations/approve` | `{token, confirmation}` | `{installed}` |
| `PUT /api/integrations/{id}/enabled` | `{enabled}` | the plugin's view |
| `PUT /api/integrations/{id}/access` | `IntegrationAccess` | the plugin's view |
| `PUT /api/integrations/{id}/config` | `{values: {name: text}}` (Task 7) | the plugin's view |
| `POST /api/integrations/{id}/retry` | | the plugin's view (Task 8) |
| `DELETE /api/integrations/{id}` | | `{ok: true}` |

- Views (camelCase): `IntegrationView { id, name, version, official, key_id, publisher_key, enabled, scopes, domains, config_fields, configured: Vec<String>, access, destinations, state, problem, connection: Option<{state, reason}> }`. `state` is one of `disabled`, `locked`, `needs_config`, `stopped`, `starting`, `running`, `crashed`, `invalid`. `PendingIntegrationView { token, id, name, version, official, key_id, publisher_key, domains, scopes, new_scopes }`.
- An upload installs at once only when the stored key is the same, was approved, and the manifest's scopes are a subset of the granted ones. Otherwise it is held. A third-party approval needs exactly `TRUST <KEYID>`; an official one needs an empty confirmation. Approving records exactly the manifest's scopes. `mix_refusal`'s official/third-party rule applies.
- Install and remove run as their own task, stop the old plugin first, and finish even if the client goes away, as `install_now` does.

- [ ] **Step 1: Write the failing tests** in `tests/integrations.rs` (world as in `plugin_routes.rs`, package from a test `IntegrationManifest`)

```rust
#[tokio::test] async fn a_third_party_integration_needs_typed_trust() {}      // wrong phrase 400 and still held; right phrase installs, scopes == ["notify"]
#[tokio::test] async fn an_official_integration_is_approved_without_a_phrase() {}
#[tokio::test] async fn an_update_under_the_same_key_installs_at_once() {}
#[tokio::test] async fn an_update_asking_for_more_is_approved_again() {}      // scopes [] then ["notify"]; pending.newScopes == ["notify"]
#[tokio::test] async fn each_upload_route_refuses_the_other_kind() {}
#[tokio::test] async fn an_id_belongs_to_one_kind() {}                        // "acme" as exchange, then as integration: 409, and the reverse
#[tokio::test] async fn access_is_checked() {}                                // "12a", 21 digits, 51 users, a duplicate, a chat id with a space: 400 each
#[tokio::test] async fn removing_deletes_files_record_and_config() {}
#[tokio::test] async fn an_integration_never_appears_as_an_exchange_plugin() {}
#[tokio::test] async fn a_package_over_the_limit_is_refused() {}              // 413
```

- [ ] **Step 2:** Run `cargo test -p mochi-server --test integrations`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-server --test integrations --test plugin_routes --test plugin_catalog --test auth`. Expected: pass.
- [ ] **Step 5:** Commit: `Install and approve integration plugins`.

---

### Task 7: The plugin's config, sealed

**Files:**
- Create: `crates/mochi-server/src/runtime/integrations/config.rs`
- Modify: `runtime/vault.rs` (enable, unlock, turn off, reset: beside each notification-channel call), `runtime/mod.rs` (plain load at start; `secrets()`)

**Interfaces:**
- Produces: `struct IntegrationConfig(BTreeMap<String, Zeroizing<String>>)` with a names-only `Debug`; `Runtime::set_integration_config(&mut self, id: &str, values: BTreeMap<String, String>) -> Result<(), ApiError>`; `Runtime::integration_secrets(&self) -> Vec<String>`; the vault helpers `seal_plain_integration_configs`, `open_sealed_integration_configs`, `open_all_sealed_integration_configs`, `unseal_integration_configs`, mirroring the channel ones. Seal context: `integration-config:<id>`.
- Rules: every manifest field is required; a field left out of the request keeps its stored value; an unknown name, an empty value or one over the limit is refused. While locked, saving is refused with "Unlock the master password before saving a plugin's settings". A stored config missing a field the installed manifest needs is `needs_config`. A sealed config that cannot be opened is skipped on unlock and refuses turning the password off.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn a_saved_secret_is_never_returned() {}       // GET has configured: ["token"]; the body lacks the value
#[tokio::test] async fn a_field_left_out_keeps_its_value() {}
#[tokio::test] async fn config_survives_every_vault_change() {}     // save, enable (no plaintext row left), restart locked, unlock, turn off: value still there
#[tokio::test] async fn a_locked_vault_refuses_a_config() {}
#[tokio::test] async fn a_config_that_cannot_be_opened_blocks_turning_the_password_off() {}
#[tokio::test] async fn a_config_secret_is_redacted_from_errors() {} // runtime.redact("x <secret>") has no secret
```

- [ ] **Step 2:** Run `cargo test -p mochi-server --test integrations config`. Expected: FAIL, the config route answers 404.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-server --test integrations --test vault`. Expected: pass.
- [ ] **Step 5:** Commit: `Seal integration config with the master password`.

---

### Task 8: Keeping the plugin running

**Files:**
- Create: `crates/mochi-server/src/runtime/integrations/keeper.rs`
- Modify: `integrations/mod.rs`, `integrations/manage.rs`, `runtime/mod.rs` (start after the actor runs; stop in `RuntimeHandle::shutdown`)

**Interfaces:**
- Produces:

```rust
pub(super) struct Keeper { supervisor: Arc<IntegrationSupervisor>, settings: watch::Sender<Settings>, jobs: mpsc::Sender<Job>, stop: watch::Sender<bool> }
pub(super) struct Job { pub destination: String, pub delivery: CardDelivery, pub users: Vec<String>, pub card: Card, pub done: Option<oneshot::Sender<Result<(), String>>> }
impl Runtime { pub(super) fn refresh_integrations(&mut self); }   // starts, reconfigures or stops keepers to match the records
```

- The keeper's loop: `supervisor.link()`; `add_secret` for each secret; subscribe to events, so no status is missed; `configure`; `destinations`; then select over stop, settings changed (configure again, then destinations), status events, jobs, and the link stopping (back to the top). It ends when the supervisor is `Crashed` or `Invalid`; the retry route starts it again.
- A job that arrives while it is restarting waits in the queue. When the keeper ends, queued jobs are dropped with one warning.
- `destinations` is asked again after each `connected` status. The answer is checked (Global Constraints' limits; a bad entry is left out; an empty `deliveries` is left out), masked, stored and followed by `Topic::Integrations`.
- What a keeper reports is applied only while `Arc::ptr_eq` says its supervisor is still the plugin's.
- A refused `configure` shows as `connection: refused` with the masked reason and does not restart the plugin.
- Stopping sends `shutdown`, waits up to 5 s, then `supervisor.shut_down()`. Runtime shutdown stops all keepers at the same time, 5 s in total.

- [ ] **Step 1: Write the failing tests** (an in-process test plugin over `serve_integration` that records calls and can be told to crash, hang or report a status)

```rust
#[tokio::test] async fn it_is_configured_then_asked_for_destinations() {}   // the call order; users and chats as saved
#[tokio::test] async fn configured_again_after_a_crash() {}
#[tokio::test] async fn a_whitelist_change_reconfigures_without_a_restart() {}  // one hello, two configure
#[tokio::test] async fn a_secret_in_a_status_is_masked() {}
#[tokio::test] async fn a_late_status_from_a_replaced_plugin_is_ignored() {}
#[tokio::test] async fn starts_after_unlock() {}                            // state "locked", then "running"
#[tokio::test] async fn a_disabled_plugin_does_not_start() {}               // and disabling a running one sends shutdown
#[tokio::test] async fn a_crashed_plugin_waits_for_a_retry() {}
#[tokio::test] async fn bad_destinations_are_left_out() {}                  // too many, a space in an id, no deliveries
#[tokio::test] async fn a_hung_plugin_does_not_hold_up_shutdown() {}        // under 8 s
```

- [ ] **Step 2:** Run `cargo test -p mochi-server --test integrations`. Expected: the new tests FAIL: nothing starts the plugin.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the same command. Expected: pass.
- [ ] **Step 5:** Commit: `Keep enabled integration plugins running and configured`.

---

### Task 9: Notifications to a plugin's destinations

**Files:**
- Modify: `runtime/notify_routing.rs`, `runtime/notify.rs`, `runtime/notify_message.rs`, `routes/notifications.rs`
- Test: `tests/integrations.rs`, plus unit tests in `notify_routing.rs`

**Interfaces:**
- `EventRoute` gains `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub plugins: BTreeMap<String, Delivery>`, keyed `<plugin id>/<destination id>`, and is no longer `Copy`. `is_off` counts it.
- `Message::card(&self) -> Card`, with the same truncation and omitted empty fields as the Discord form, and no Markdown or HTML escaping: the plugin does its own.
- `Runtime::set_notify_routing` refuses a key whose plugin is not installed, and a delivery the destination does not offer. `from_stored` drops malformed keys instead of failing. Removing a plugin removes its keys.
- A key whose plugin is installed but does not report that destination now is kept and sends nothing.
- `notify` sends to a plugin only if `notify` is among its granted scopes. A ping sends the ids of the users marked `ping`.
- `NotificationSettings` gains `plugins: Vec<{ key, plugin, name, private, deliveries }>`. The test-notification route also sends to each plugin destination once, with its own result.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn a_routing_without_plugins_is_stored_as_before() {}          // same JSON bytes as today
#[test] fn only_a_plugin_route_is_not_off() {}
#[tokio::test] async fn an_event_reaches_the_chosen_destination() {}   // agent paused -> one deliver, the card's title and fields
#[tokio::test] async fn a_ping_names_only_marked_users() {}
#[tokio::test] async fn nothing_is_sent_without_the_notify_scope() {}
#[tokio::test] async fn a_delivery_the_destination_lacks_is_refused() {}
#[tokio::test] async fn removing_a_plugin_clears_its_routes() {}
#[tokio::test] async fn a_hung_plugin_delays_nothing_else() {}         // the desktop note and the captured Discord message are there at once
#[tokio::test] async fn a_test_notification_reports_each_destination() {}
```

- [ ] **Step 2:** Run `cargo test -p mochi-server notify_routing` and `cargo test -p mochi-server --test integrations`. Expected: does not compile.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p mochi-server`. Expected: pass, with every phase 1 notification test unchanged.
- [ ] **Step 5:** Commit: `Send notifications to integration plugins`.

---

### Task 10: Settings > Integrations

**Files:**
- Create: `apps/web/src/components/IntegrationsCard.tsx`, `apps/web/test/integrations-card.test.tsx`
- Modify: `packages/shared/src/domain.ts` (view types, `Topic`), `apps/web/src/store.ts`, `apps/web/src/pages/Settings.tsx` (tab `integrations`, after Notifications), `apps/web/src/components/ExchangesCard.tsx` (export `PluginKey`, `STATE_LABEL`), the three locale files

**Interfaces:**
- Consumes: the routes and views of Task 6.
- Produces: `IntegrationsView` (no requests), `IntegrationApproval`, `AccessEditor`, `IntegrationsCard`.
- Each plugin shows its name, version, official or third party, state, connection and reason, permissions, sites, an on/off switch, its config fields, its whitelist (id, label, ping) and its chats (id, label), Retry and Remove.
- Secret fields are password inputs, always empty, with "Saved" when configured. Saving sends only the fields that were typed in.
- The approval dialog shows the Global Constraints' full-access sentence, the permissions in words (`notify`: "Send your notifications"), the sites and the key. New permissions on an update are marked. Third party types `TRUST <KEYID>`; official has an Approve button.
- Beside the chats: "Everyone in a chat you add sees what is posted there."
- With nothing installed: "No integration plugins are installed." It does not promise Discord or Telegram.
- The approval dialog survives changing tabs, as on the Exchanges tab.

- [ ] **Step 1: Write the failing tests**

```tsx
it('says the plugin has full local access before approval')
it('needs the exact phrase for a third-party plugin, and none for an official one')
it('marks permissions an update adds')
it('never shows a saved secret, and sends only fields that were typed')
it('shows why a plugin is not connected')
it('shows locked and needs-config states with what to do')
```

- [ ] **Step 2:** Run `pnpm test`. Expected: FAIL, no `IntegrationsCard`.
- [ ] **Step 3:** Implement, with translations.
- [ ] **Step 4:** Run `pnpm test` and `pnpm typecheck`. Expected: pass, `catalog.test.ts` included.
- [ ] **Step 5:** Commit: `Add Settings > Integrations`.

---

### Task 11: Plugin columns in the routing table

**Files:**
- Modify: `apps/web/src/components/NotificationsCard.tsx`, `apps/web/test/notifications.test.ts`, the three locale files

**Interfaces:**
- Consumes: `NotificationSettings.plugins` and `EventRoute.plugins` (Task 9).
- One column per plugin destination, headed `<plugin> · <destination>`, offering Off plus its own deliveries. A missing key reads as Off. Saving keeps keys that have no column. The table scrolls sideways inside its card.

- [ ] **Step 1: Write the failing tests**

```ts
it('offers only what the destination can do')
it('reads a missing plugin route as off')
it('keeps routes of destinations that are not shown')
```

- [ ] **Step 2:** Run `pnpm test`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `pnpm test` and `pnpm typecheck`. Expected: pass.
- [ ] **Step 5:** Commit: `Route notifications to plugin destinations in Settings`.

---

### Task 12: Guide, real-process check and PR

**Files:**
- Create: `docs/INTEGRATION_PROTOCOL.md`
- Modify: `docs/PLUGIN_PROTOCOL.md` (link), `AGENTS.md` (layout lines; "an integration plugin receives only its own config"), `README.md`, `scripts/plugin-package.test.mjs`, the spec ("Amendments, phase 2": this plan's deviations)

- [ ] **Step 1:** Write the guide: lines, methods, events, errors, manifest, limits and timeouts, packaging (pointing at `PLUGIN_PROTOCOL.md`). Say that protocol 1 may change until the first official plugin ships, and that commands do not exist yet. The README says the same and names no working bot.
- [ ] **Step 2:** Add a script test: `signedManifestText` keeps an integration manifest's `kind` and `scopes`. Run `node --test "scripts/*.test.mjs"`. Expected: pass.
- [ ] **Step 3:** In a temporary data folder, start the real server, package a small integration program built on `serve_integration` (an example in `mochi-plugin-sdk`, `examples/log-integration.rs`, that writes each card's title to stderr) with a throwaway key, then upload, approve, configure and send a test notification. Expected: the log shows the title and `***` for the secret. Open both settings tabs in the browser and check them.
- [ ] **Step 4:** Run everything: `cargo fmt --all -- --check`; `cargo test --workspace --exclude mochi-launcher --no-fail-fast`; `cargo clippy --workspace --all-targets -- -D warnings`; `pnpm test`; `pnpm typecheck`; `pnpm build`. Expected: all pass.
- [ ] **Step 5:** Run `coderabbit review --agent --base dev`, fix valid findings, and run the affected checks again.
- [ ] **Step 6:** Commit, check that `gh auth status` shows `rinnyanneko`, push, and open a ready-for-review PR to `dev`. Do not merge.
