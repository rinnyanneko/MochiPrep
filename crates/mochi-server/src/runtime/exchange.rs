//! Exchange accounts (`runtime.ts` "exchange accounts"): connecting a key through every check,
//! disconnecting, arming and disarming, the arming rules agents follow, and the status read
//! model. The sync loop and the unlock reconnect are in `exchange_sync.rs`.
//!
//! Network work never runs on the runtime task: a connect checks and snapshots on the task,
//! talks to the exchange's plugin off it, and comes back to write what it learned.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use mochi_core::paper::PaperStore;
use mochi_decimal::Dec;
use mochi_domain::jsnum::js_string_to_number;
use mochi_domain::{
    default_account_config, default_live_limits, AccountVenue, Environment, ExchangeId,
    InstrumentSpecification, PaperAccount, PositionSide, RiskSettings, Topic, VaultStatus,
};
use mochi_exchange::engine::{ExchangeEngine, UnprotectedFill};
use mochi_exchange::venue::{AccountModeIssue, VenueAccountConfig, VenueAdapter};
use mochi_plugin_host::PluginVenue;
use mochi_plugin_protocol::manifest::Manifest;
use mochi_store::rows;
use mochi_vault::{exchange_context, seal};
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::Value;
use zeroize::Zeroizing;

use super::agent_execution::loosens;
use super::exchange_sync::{Grace, SyncFailure};
use super::execution::{
    exchange_engine, exchange_of, new_shown_id, ExchangeSession, SessionLink, WeakRuntimeHandle,
};
use super::plugins::{display_name, PluginStateView};
use super::redact::redact_secrets;
use super::{internal_error, unix_ms, Runtime, RuntimeHandle};
use crate::error::ApiError;
use crate::validate::{credential_refusal, OkxConnectInput};

/// The words that arm a real-money account. Typed, never stored, never implied by unlocking.
pub const ARM_PHRASE: &str = "TRADE REAL MONEY";

/// What a connect, a reconnect or a sync can change in the web app.
const CONNECTED: &[Topic] = &[
    Topic::Accounts,
    Topic::Positions,
    Topic::Orders,
    Topic::Exchange,
    Topic::Arena,
];

/// `ExchangeStatus`, keys in Node's order.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExchangeStatus {
    pub account_id: String,
    pub name: String,
    pub venue: AccountVenue,
    pub connected: bool,
    pub saved: bool,
    pub armed: bool,
    pub healthy: bool,
    pub last_sync_at: Option<i64>,
    pub error: Option<String>,
    pub limits: RiskSettings,
    /// The state of the exchange's plugin. Not in Node, which had no plugins.
    pub plugin: PluginStateView,
    /// The connected key can transfer funds out of the account (see [`TRANSFER_WARNING`]).
    /// False while disconnected: only a connect reads the key's permissions. Left out when false,
    /// so an OKX account's status stays exactly as it was (OKX keys never can).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub can_transfer: bool,
    /// The exchange could not report the connected key's permissions (see
    /// [`permissions_unverified_warning`]); only a Demo key connects so. Left out when false, so OKX and
    /// Bybit statuses stay exactly as they were.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub permissions_unverified: bool,
    /// Open positions left without an exchange-held stop because their fill's stop could not be
    /// placed, on an exchange that places protection after the fill. Left out when there are
    /// none, which is always so on OKX and Bybit, whose stops come with the entry.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unprotected_fills: Vec<UnprotectedFillView>,
    /// The connected session, which arming names so that it applies to the `limits` shown with
    /// it (see `ExchangeSession::shown_id`). Absent while disconnected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// One of [`ExchangeStatus::unprotected_fills`]: the pair, the side of its position, why its stop
/// is missing, and since when (ms).
#[derive(Debug, Clone, Serialize)]
pub struct UnprotectedFillView {
    pub symbol: String,
    pub side: PositionSide,
    pub reason: String,
    pub since: i64,
}

impl From<UnprotectedFill> for UnprotectedFillView {
    fn from(fill: UnprotectedFill) -> Self {
        UnprotectedFillView {
            symbol: fill.symbol,
            side: fill.side,
            reason: fill.reason,
            since: fill.since,
        }
    }
}

/// How texts name the exchange of `venue`; paper is never an exchange's, so it never reaches one.
/// A connect read through a plugin that was replaced or removed meanwhile: its listing and
/// brackets must not overwrite what the new one read.
fn stale_plugin(exchange: &ExchangeId) -> ApiError {
    ApiError::conflict(format!(
        "The {} plugin changed while connecting. Connect again.",
        display_name(exchange)
    ))
}

fn venue_name(venue: &AccountVenue) -> String {
    exchange_of(venue).map_or_else(
        || display_name(&ExchangeId::okx()),
        |(e, _)| display_name(&e),
    )
}

/// A connect to any exchange: its plugin's credential fields by name, wiped when dropped.
pub struct ExchangeConnect {
    pub name: String,
    /// The exchange and environment, e.g. `OKX_LIVE`.
    pub environment: AccountVenue,
    pub fields: BTreeMap<String, Zeroizing<String>>,
    pub limits: RiskSettings,
    /// Save the key sealed by the master password.
    pub remember: bool,
}

impl From<&OkxConnectInput> for ExchangeConnect {
    /// OKX's three fields, as its plugin names them.
    fn from(input: &OkxConnectInput) -> Self {
        let fields = [
            ("api_key", &input.api_key),
            ("secret_key", &input.secret_key),
            ("passphrase", &input.passphrase),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), Zeroizing::new(value.clone())))
        .collect();
        ExchangeConnect {
            name: input.name.clone(),
            environment: input.environment.clone(),
            fields,
            limits: input.limits.clone(),
            remember: input.remember,
        }
    }
}

/// A field's name in a saved key: `api_key` is `apiKey`.
pub(super) fn saved_name(field: &str) -> String {
    let mut parts = field.split('_');
    let mut name = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            name.extend(first.to_uppercase());
            name.push_str(chars.as_str());
        }
    }
    name
}

/// A saved key: the fields in the manifest's order, then the environment. For OKX that is
/// Node's `SavedOkxCredentials`, byte for byte as `JSON.stringify` writes it.
struct SavedKey<'a> {
    fields: Vec<(String, &'a str)>,
    environment: &'a AccountVenue,
}

impl Serialize for SavedKey<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.fields.len() + 1))?;
        for (name, value) in &self.fields {
            map.serialize_entry(name, value)?;
        }
        map.serialize_entry("environment", self.environment)?;
        map.end()
    }
}

/// Every field is present: `connect_now` checked them first.
fn saved_key(input: &ExchangeConnect, manifest: &Manifest) -> Result<Zeroizing<String>, ApiError> {
    let fields = manifest
        .credential_fields
        .iter()
        .filter_map(|field| {
            let value = input.fields.get(&field.name)?;
            Some((saved_name(&field.name), value.as_str()))
        })
        .collect();
    let saved = SavedKey {
        fields,
        environment: &input.environment,
    };
    serde_json::to_string(&saved)
        .map(Zeroizing::new)
        .map_err(|_| internal_error())
}

/// The values of the key a session was connected with, kept for redaction and wiped when
/// dropped.
pub(super) type Secrets = Vec<Zeroizing<String>>;

/// The longest main-account uid kept. Exchange uids are numeric and short; this only bounds what
/// a plugin could make the owner's database and screen carry.
const MASTER_UID_MAX: usize = 64;

/// The main account a key's account belongs to, for a sub-account only. OKX reports its own uid
/// as the main uid on a main account, so a value equal to the account's own is no group. What a
/// plugin reports is untrusted text that reaches the screen, so anything but a plain id is dropped.
fn sub_account_master(config: &VenueAccountConfig) -> Option<String> {
    let master = config.master_uid.as_deref()?;
    let plain = !master.is_empty()
        && master.len() <= MASTER_UID_MAX
        && master
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    (plain && Some(master) != config.uid.as_deref()).then(|| master.to_string())
}

/// Why the account a key belongs to may not be connected, checked in Node's order (steps 2-5).
/// `name` is the venue's, as the texts show it. The texts are the core's: a plugin only says
/// which setting is wrong (`account_mode_issue`), and without one OKX's Spot mode text applies.
fn key_refusal(
    config: &VenueAccountConfig,
    name: &str,
    environment: Environment,
) -> Option<String> {
    // First, whatever else the plugin said: a key whose permissions were not read may be one
    // that can withdraw, and real money is never risked on that. A Demo key moves no real money,
    // so it connects with a warning instead (owner decision A).
    if config.permissions_unverified && environment == Environment::Live {
        return Some(format!(
            "{name} did not report this key's permissions. MochiPrep connects a live key only when it can check that the key cannot withdraw."
        ));
    }
    if config.can_withdraw {
        return Some("This API key has withdrawal permission. Create a key without it.".into());
    }
    if !config.can_trade {
        return Some("This API key has no trade permission.".into());
    }
    if !config.one_way_mode {
        return Some(format!(
            "Set {name} position mode to one-way (net) first. MochiPrep does not support hedge mode."
        ));
    }
    // An issue named refuses even if the plugin also called the mode fine: the safer reading.
    match config.account_mode_issue {
        Some(AccountModeIssue::NotUnified) => Some(format!(
            "This {name} account is not a Unified Trading Account. MochiPrep trades {name} perpetuals only in a Unified Trading Account."
        )),
        Some(AccountModeIssue::NotIsolatedMargin) => Some(format!(
            "Set this {name} account's margin mode to Isolated Margin first. MochiPrep does not support cross or portfolio margin on {name}."
        )),
        Some(AccountModeIssue::MultiAssets) => Some(format!(
            "Turn off Multi-Assets Mode on this {name} futures account first. MochiPrep trades {name} perpetuals only in Single-Asset Mode with isolated margin."
        )),
        Some(AccountModeIssue::PortfolioMargin) => Some(format!(
            "This {name} account uses Portfolio Margin. MochiPrep trades {name} perpetuals only in a classic USDⓈ-M futures account."
        )),
        None if !config.account_mode_ok => Some(format!(
            "This {name} account is in Spot mode, which cannot trade perpetuals. Switch it to Futures mode."
        )),
        None => None,
    }
}

/// What the owner should know about a key that connected: a key that can move funds out of the
/// account (Bybit's transfer permissions) may trade, but it is said.
pub const TRANSFER_WARNING: &str = "This key can transfer funds out of this account. MochiPrep never transfers, but anyone holding the key could.";

/// A Demo key whose permissions the exchange could not report (Binance Demo has no permission
/// endpoint); `name` is the venue's. A live one never connects (see [`key_refusal`]).
fn permissions_unverified_warning(name: &str) -> String {
    format!("{name} Demo cannot report this key's permissions. Demo funds are not real.")
}

fn key_warnings(config: &VenueAccountConfig, name: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    if config.permissions_unverified {
        warnings.push(permissions_unverified_warning(name));
    }
    if config.can_transfer {
        warnings.push(TRANSFER_WARNING.to_string());
    }
    warnings
}

/// The account a connect must turn out to be for. A key for any other is refused before an
/// account, its ceilings, its session or its saved key changes.
pub(super) enum BoundTo {
    /// The account a saved key was saved for, as an unlock reconnects it. It never replaces a
    /// session: one that is open is the owner's, and so is its arming.
    SavedKey(String),
    /// The account the owner chose to reconnect by hand. It replaces that account's session, as
    /// any connect by hand does.
    Chosen(String),
}

/// A connect that registered its session, with what the owner should be told about the key.
pub struct Connected {
    pub account: PaperAccount,
    pub warnings: Vec<String>,
}

/// What one account's contract reported beyond its size: the highest leverage and the
/// maintenance margin rate, each only when reported (and positive).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Bracket {
    pub max_leverage: Option<u32>,
    pub maintenance_margin_rate: Option<Dec>,
}

impl Bracket {
    /// Two accounts' brackets for one pair: the lower leverage and the higher rate, so a spec
    /// shared by both accounts never lets either size past its own limit.
    pub fn stricter(&self, other: &Bracket) -> Bracket {
        Bracket {
            max_leverage: match (self.max_leverage, other.max_leverage) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
            maintenance_margin_rate: match (
                &self.maintenance_margin_rate,
                &other.maintenance_margin_rate,
            ) {
                (Some(a), Some(b)) => Some(if a.cmp_value(b).is_ge() { a } else { b }.clone()),
                (a, b) => a.clone().or_else(|| b.clone()),
            },
        }
    }
}

/// Why the contract check refused: the exchange refused a read, or what it answered no longer
/// matches the specs orders are sized from.
enum ContractRefusal {
    Exchange(SyncFailure),
    Mismatch(String),
}

/// Step 6: every registered pair, added ones included, since sizing reads these values on every
/// order. One lookup per pair, in order, stopping at the first failure. Passed, it gives the
/// leverage and maintenance margin each contract reported, which only an exchange whose public
/// list leaves them out (Binance's, per account) sends.
async fn contract_refusal(
    venue: &dyn VenueAdapter,
    specs: &[InstrumentSpecification],
) -> Result<Vec<(String, Bracket)>, ContractRefusal> {
    let mut brackets = Vec::new();
    for spec in specs {
        let contract = venue.contract(&spec.symbol).await.map_err(|error| {
            // The exchange refused the read: kept as its failure, so its code survives.
            ContractRefusal::Exchange(SyncFailure::new(&error.into()))
        })?;
        // `Number(a) !== Number(b)`: NaN never matches, so a missing field refuses too.
        if js_string_to_number(&contract.contract_value)
            != js_string_to_number(&spec.venue_contract_value)
            || js_string_to_number(&contract.lot_size) != js_string_to_number(&spec.venue_lot_size)
        {
            return Err(ContractRefusal::Mismatch(format!(
                "{} contract specs for {} changed. Refusing to size orders from stale values.",
                venue.name(),
                spec.symbol
            )));
        }
        let bracket = Bracket {
            max_leverage: contract.max_leverage.filter(|&leverage| leverage > 0),
            maintenance_margin_rate: contract
                .maintenance_margin_rate
                .and_then(|rate| Dec::parse(&rate).ok())
                .filter(|rate| !rate.is_zero() && !rate.is_negative()),
        };
        if bracket.max_leverage.is_some() || bracket.maintenance_margin_rate.is_some() {
            brackets.push((spec.symbol.clone(), bracket));
        }
    }
    Ok(brackets)
}

impl RuntimeHandle {
    /// Node's `connectOkx`: verifies a key before anything can trade on it, then registers the
    /// session. `account_id` is the account the owner chose to reconnect, whose key it must be;
    /// `None` connects whichever account the key belongs to. Runs as its own task, so a client
    /// that goes away cannot stop it between writing the account and registering its session.
    pub async fn connect_okx(
        &self,
        input: OkxConnectInput,
        account_id: Option<String>,
    ) -> Result<PaperAccount, ApiError> {
        self.connect_exchange(ExchangeConnect::from(&input), account_id)
            .await
    }

    /// [`Self::connect_okx`] for the exchange `input.environment` names, through its plugin.
    pub async fn connect_exchange(
        &self,
        input: ExchangeConnect,
        account_id: Option<String>,
    ) -> Result<PaperAccount, ApiError> {
        self.connect(input, account_id)
            .await
            .map(|connected| connected.account)
    }

    /// [`Self::connect_exchange`], with what the owner should be told about the key.
    pub async fn connect(
        &self,
        input: ExchangeConnect,
        account_id: Option<String>,
    ) -> Result<Connected, ApiError> {
        let handle = self.clone();
        let bound_to = account_id.map(BoundTo::Chosen);
        tokio::spawn(async move { handle.connect_now(input, bound_to, None).await })
            .await
            .unwrap_or_else(|_| Err(internal_error()))
    }

    /// `epoch` is the session count the connect counts from (see `Runtime::session_seq`); `None`
    /// takes the current one in step 1. A reconnect passes the one it read its saved key under,
    /// so a disconnect, manual connect or forgotten key after that read is never undone.
    pub(super) async fn connect_now(
        &self,
        input: ExchangeConnect,
        bound_to: Option<BoundTo>,
        epoch: Option<u64>,
    ) -> Result<Connected, ApiError> {
        let (exchange, _) = exchange_of(&input.environment)
            .ok_or_else(|| ApiError::bad_request("Not an exchange environment"))?;
        // Another exchange's plugin is in use from the first step to the last, so it is never
        // stopped as idle under a connect, and its idle time counts from when the last connect
        // ended. OKX's plugin is never stopped, so its connects are as they were.
        if exchange == ExchangeId::okx() {
            return self.connect_steps(input, bound_to, epoch).await;
        }
        let _connecting = self.use_plugin(&exchange).await?;
        self.connect_steps(input, bound_to, epoch).await
    }

    /// Keeps `exchange`'s plugin from being stopped as idle while the guard lives.
    pub(super) async fn use_plugin(&self, exchange: &ExchangeId) -> Result<Connecting, ApiError> {
        // Counted in the step that finds no idle stop of the plugin under way: a connect that
        // arrives while one is waits for it, then starts the plugin anew.
        let id = exchange.clone();
        self.after_idle_stop(exchange, move |r| r.note_connecting(&id, true))
            .await?;
        // Ended however the connect ends, a dropped request's included.
        Ok(Connecting {
            runtime: self.downgrade(),
            exchange: exchange.clone(),
        })
    }

    async fn connect_steps(
        &self,
        input: ExchangeConnect,
        bound_to: Option<BoundTo>,
        epoch: Option<u64>,
    ) -> Result<Connected, ApiError> {
        let (exchange, environment) = exchange_of(&input.environment)
            .ok_or_else(|| ApiError::bad_request("Not an exchange environment"))?;
        let remember = input.remember;
        let is_okx = exchange == ExchangeId::okx();
        // 1. Before any network call: the account the owner chose, the plugin, then the vault. The
        // quotes the engine checks orders against are the exchange's own: OKX's live feed, or the
        // feed of the exchange's plugin, started here with it.
        let (gate, plugin, now, live, specs, epoch, vault) = self
            .call({
                let exchange = exchange.clone();
                let fields = input.fields.clone();
                let chosen = match &bound_to {
                    Some(BoundTo::Chosen(id)) => Some((id.clone(), input.environment.clone())),
                    _ => None,
                };
                move |r| {
                    if let Some((id, environment)) = chosen {
                        r.chosen_account(&id, &environment)?;
                    }
                    let plugin = r.plugins.venue(&exchange)?;
                    if remember && r.vault_status()? != VaultStatus::Unlocked {
                        return Err(ApiError::bad_request(format!(
                            "Set a master password and unlock it to save {} keys",
                            display_name(&exchange)
                        )));
                    }
                    // Exactly the fields the plugin asks for, or nothing is started, sent or
                    // saved.
                    if let Some(text) = credential_refusal(&fields, &plugin.1) {
                        return Err(ApiError::bad_request(text));
                    }
                    let epoch = epoch.unwrap_or(r.session_seq);
                    #[cfg(feature = "test-seams")]
                    let gate = r.test_hooks.connect_gate.take();
                    #[cfg(not(feature = "test-seams"))]
                    let gate = ();
                    // OKX's registry is kept in step with its pairs; another exchange's is read
                    // from its plugin below.
                    let specs = is_okx.then(|| r.contract_specs(&exchange));
                    Ok((
                        gate,
                        plugin,
                        r.exchange_clock.clone(),
                        r.exchange_feed(&exchange),
                        specs,
                        epoch,
                        r.vault.generation,
                    ))
                }
            })
            .await??;
        let (supervisor, manifest) = plugin;
        // What this connect reads is kept only while this is still the exchange's plugin.
        let started_with = supervisor.clone();
        let secrets: Secrets = input.fields.values().cloned().collect();
        let saved = saved_key(&input, &manifest)?;
        // Starts the plugin if it is not running, and hands it the key.
        let streams = manifest.capabilities.account_stream;
        let venue = match PluginVenue::open(supervisor, manifest, environment, input.fields.clone())
            .await
        {
            Ok(venue) => Arc::new(venue),
            Err(error) => return Err(self.refused(error.to_string(), &secrets).await),
        };
        let account_watch =
            super::execution::AccountWatch::start(&venue, streams, self.downgrade());
        let adapter: Arc<dyn VenueAdapter> = venue;

        // Another exchange's contract specs come from its own plugin, read fresh now: the
        // registry its engine sizes orders from and the contract check compares against.
        let specs = match specs {
            Some(specs) => specs,
            None => {
                let listed = match live.list_instruments(true).await {
                    Ok(listed) => listed,
                    Err(text) => return Err(self.refused(text, &secrets).await),
                };
                let exchange = exchange.clone();
                let started_with = started_with.clone();
                // Pairs a partial listing left waiting for their brackets are checked too: this
                // read is what completes them (ruling 2).
                self.call(move |r| {
                    if !r.plugins.is_current(&exchange, &started_with) {
                        return Err(stale_plugin(&exchange));
                    }
                    r.fill_exchange_registry(&exchange, listed);
                    Ok(r.known_specs(&exchange))
                })
                .await??
            }
        };

        // 2-6. The checks that ask the exchange: its account config first, then each contract.
        let config = match adapter.account_config().await {
            Ok(config) => config,
            Err(error) => {
                let failure = SyncFailure::new(&error.into());
                return Err(self.refused_for(&failure, &secrets).await);
            }
        };
        if let Some(text) = key_refusal(&config, adapter.name(), environment) {
            return Err(self.refused(text, &secrets).await);
        }
        let brackets = match contract_refusal(&*adapter, &specs).await {
            Ok(brackets) => brackets,
            Err(ContractRefusal::Exchange(failure)) => {
                return Err(self.refused_for(&failure, &secrets).await)
            }
            Err(ContractRefusal::Mismatch(text)) => return Err(self.refused(text, &secrets).await),
        };
        // Ruling 7: leverage and maintenance margin that only this account's contracts report.
        // Kept even if this connect is refused later: they are still the exchange's limits for
        // this key's account, and only ever tighten what another account read.
        if !is_okx && !brackets.is_empty() {
            let exchange = exchange.clone();
            self.call(move |r| {
                if !r.plugins.is_current(&exchange, &started_with) {
                    return Err(stale_plugin(&exchange));
                }
                r.note_brackets(&exchange, environment, brackets);
                Ok(())
            })
            .await??;
        }
        let warnings = key_warnings(&config, adapter.name());
        let can_transfer = config.can_transfer;
        let permissions_unverified = config.permissions_unverified;
        let master_uid = sub_account_master(&config);
        // A config without a uid gives the empty string.
        let uid = config.uid.unwrap_or_default();
        #[cfg(feature = "test-seams")]
        if let Some(gate) = gate {
            gate.pass().await;
        }
        #[cfg(not(feature = "test-seams"))]
        let () = gate;

        // 7. The account row. A new one is written before the first sync, as Node writes it; an
        // existing one keeps its limits until registration, so a connect refused there leaves
        // them as they were.
        let (name, venue, limits) = (
            input.name.clone(),
            input.environment.clone(),
            input.limits.clone(),
        );
        let from_saved_key = matches!(bound_to, Some(BoundTo::SavedKey(_)));
        let account = self
            .call(move |r| {
                let account = r.okx_account(name, venue, uid, master_uid, limits, bound_to)?;
                // Checked before the first sync too, so a connect that will be refused does not
                // reconcile an account the owner has just disconnected or connected anew.
                r.registration_refusal(&account, from_saved_key, epoch)?;
                r.restore_retired_order(&account.id)
                    .map_err(|error| r.api_error(error))?;
                Ok::<_, ApiError>(account)
            })
            .await??;

        // 8-9. A verified position snapshot can support reduce-only exits even if protection
        // reconciliation failed. The engine remains unhealthy until a full sync succeeds.
        let armed = Arc::new(AtomicBool::new(false));
        let link = SessionLink::new(&account.id, epoch);
        let engine = exchange_engine(
            self.downgrade(),
            &account.id,
            exchange.clone(),
            environment,
            adapter,
            now,
            live,
            armed.clone(),
            link.clone(),
        );
        let sync = engine
            .sync_before_registration()
            .await
            .map_err(|error| SyncFailure::new(&error));
        if let Err(error) = &sync {
            if engine.last_sync().is_none() {
                // A sync whose writes were refused because the account changed meanwhile says why.
                let changed = account.clone();
                let refusal = self
                    .call(move |r| {
                        r.registration_refusal(&changed, from_saved_key, epoch)
                            .err()
                    })
                    .await?;
                return Err(match refusal {
                    Some(refusal) => refusal,
                    None => self.refused_for(error, &secrets).await,
                });
            }
        }
        let session = ExchangeSession {
            was_healthy: true,
            failing: None,
            _account_watch: account_watch,
            positions_seen: None,
            engine: engine.clone(),
            exchange,
            environment,
            armed,
            shown_id: new_shown_id(),
            secrets,
            link,
            can_transfer,
            permissions_unverified,
        };
        // 10-12. Register, save or forget the key, and take the first balance.
        let remember = remember.then_some(vault);
        self.call(move |r| {
            let account_id = account.id.clone();
            let registered =
                r.register_session(account, session, remember, &saved, from_saved_key, epoch);
            if sync.is_err() {
                // A failed sync settles nothing, so its pass number does not matter. A connect
                // whose first sync fails is no brief drop: its agents pause at once.
                r.after_sync(&account_id, &engine, sync, 0, Grace::None);
            }
            registered.map(|account| Connected { account, warnings })
        })
        .await?
    }

    /// A refusal, as Node's error handler sends it: 400, the key's own values removed too.
    async fn refused(&self, text: String, secrets: &Secrets) -> ApiError {
        let text = redact_secrets(&text, secrets.iter().map(|s| s.as_str()));
        match self.call(move |r| r.api_error(text)).await {
            Ok(error) | Err(error) => error,
        }
    }

    /// [`Self::refused`] for a failure whose cause the operation log may name. The code in it
    /// came from outside, so the key's own values are removed from it too.
    async fn refused_for(&self, failure: &SyncFailure, secrets: &Secrets) -> ApiError {
        let cause = redact_secrets(&failure.cause(), secrets.iter().map(|s| s.as_str()));
        self.refused(failure.text.clone(), secrets)
            .await
            .with_log_cause(cause)
            .with_refusal_code(failure.code.clone())
    }
}

/// A connect to another exchange, or a read of its contracts, under way: while it lives, that
/// exchange's plugin is in use.
pub(super) struct Connecting {
    runtime: WeakRuntimeHandle,
    exchange: ExchangeId,
}

impl Drop for Connecting {
    fn drop(&mut self) {
        // A stopped runtime, or none to run on, has nothing left to stop.
        let (Some(runtime), Ok(tokio)) = (
            self.runtime.upgrade(),
            tokio::runtime::Handle::try_current(),
        ) else {
            return;
        };
        let exchange = self.exchange.clone();
        tokio.spawn(async move {
            let _ = runtime
                .call(move |r| r.note_connecting(&exchange, false))
                .await;
        });
    }
}

impl Runtime {
    /// The account the owner chose to reconnect on `environment`. One on another exchange or
    /// environment answers as an unknown one, as on the other account routes.
    fn chosen_account(
        &self,
        id: &str,
        environment: &AccountVenue,
    ) -> Result<PaperAccount, ApiError> {
        let account = self.require_account(id)?;
        if account.venue != *environment {
            return Err(ApiError::not_found("Unknown account"));
        }
        Ok(account)
    }

    /// Step 7: the account this key belongs to, by venue and OKX uid, or a new one. An existing
    /// account's limits are written at registration. A key for another account than `bound_to`
    /// names is refused, and nothing is written.
    fn okx_account(
        &mut self,
        name: String,
        environment: AccountVenue,
        uid: String,
        master_uid: Option<String>,
        limits: RiskSettings,
        bound_to: Option<BoundTo>,
    ) -> Result<PaperAccount, ApiError> {
        let store = self.engine().store();
        let existing = store
            .list_accounts()
            .map_err(|e| self.api_error(e))?
            .into_iter()
            .find(|a| a.venue == environment && a.exchange_uid.as_deref() == Some(uid.as_str()));
        let is_for = |id: &String| existing.as_ref().is_some_and(|a| a.id == *id);
        match &bound_to {
            Some(BoundTo::SavedKey(id)) if !is_for(id) => {
                return Err(ApiError::bad_request(format!(
                    "The saved API key now belongs to a different {} account. Reconnect it by hand.",
                    venue_name(&environment)
                )));
            }
            Some(BoundTo::Chosen(id)) if !is_for(id) => {
                // Read again: it may have been deleted while the exchange was answering.
                let chosen = self.chosen_account(id, &environment)?.name;
                return Err(ApiError::bad_request(format!(
                    "This API key belongs to a different {} account than {chosen}, so nothing was changed. Enter a key made on {chosen}, or connect the other account separately.",
                    venue_name(&environment)
                )));
            }
            _ => {}
        }
        match existing {
            Some(mut account) => {
                // The name stays: only the limits and the main account come from the connect. The
                // main account is rewritten every time, since a key can be re-issued under
                // another one.
                account.live_limits = Some(limits);
                account.master_uid = master_uid;
                Ok(account)
            }
            None => {
                let zero = || "0".to_string();
                let account = PaperAccount {
                    id: format!("acct_{}", uuid::Uuid::new_v4()),
                    name,
                    source: mochi_domain::DataSource::Live,
                    venue: environment,
                    market_exchange: None,
                    exchange_uid: Some(uid),
                    master_uid,
                    group_label: None,
                    live_limits: Some(limits),
                    is_demo: false,
                    initial_balance: zero(),
                    wallet_balance: zero(),
                    used_margin: zero(),
                    realized_pnl: zero(),
                    fees_paid: zero(),
                    funding_paid: zero(),
                    config: default_account_config(),
                    created_at: unix_ms(),
                };
                store
                    .insert_account(&account)
                    .map_err(|e| self.api_error(e))?;
                Ok(account)
            }
        }
    }

    /// Whether `account_id`'s session or saved key changed (a session registered, a disconnect,
    /// a key forgotten) after a connect counting from `epoch` started.
    pub(super) fn session_changed_since(&self, account_id: &str, epoch: u64) -> bool {
        self.session_changed_at
            .get(account_id)
            .is_some_and(|&at| at > epoch)
    }

    /// Notes a change to `account_id`'s session or saved key, so a connect still out on OKX
    /// cannot undo it.
    pub(super) fn bump_session(&mut self, account_id: &str) {
        self.session_seq += 1;
        self.session_changed_at
            .insert(account_id.to_string(), self.session_seq);
    }

    /// Why a connect counting from `epoch` may not register: its account changed meanwhile, or,
    /// for a saved key's reconnect, the account is already connected (by hand, so the owner's
    /// session and arming stand).
    fn registration_refusal(
        &self,
        account: &PaperAccount,
        from_saved_key: bool,
        epoch: u64,
    ) -> Result<(), ApiError> {
        if self.session_changed_since(&account.id, epoch) {
            return Err(ApiError::bad_request(format!(
                "{} was connected, disconnected or had its saved key changed while connecting to {}. Connect it again if you want it.",
                account.name,
                venue_name(&account.venue)
            )));
        }
        if let Some((exchange, _)) = exchange_of(&account.venue) {
            if self
                .plugin_changed_at
                .get(&exchange)
                .is_some_and(|&at| at > epoch)
            {
                return Err(ApiError::bad_request(format!(
                    "{} was not connected: the {} plugin was changed while connecting. Connect it again.",
                    account.name,
                    display_name(&exchange)
                )));
            }
        }
        if from_saved_key && self.exchanges.contains_key(&account.id) {
            return Err(ApiError::bad_request(format!(
                "{} is already connected.",
                account.name
            )));
        }
        Ok(())
    }

    /// Steps 10-12, after the first position and balance snapshot. A manual session replaces the old one,
    /// which resets arming to the venue's default. A connect whose account changed while it was
    /// out (see [`Self::registration_refusal`]) registers nothing and saves nothing. `remember`
    /// is the vault generation the owner asked to save the key under.
    fn register_session(
        &mut self,
        mut account: PaperAccount,
        session: ExchangeSession,
        remember: Option<u64>,
        saved: &str,
        from_saved_key: bool,
        epoch: u64,
    ) -> Result<PaperAccount, ApiError> {
        if let Err(error) = self.registration_refusal(&account, from_saved_key, epoch) {
            let _ = session.engine.retire();
            return Err(error);
        }
        // The limits this connect brought, written before the old session is touched: a
        // failed write leaves that session connected, so its positions can still be closed.
        let previous = self
            .engine()
            .store()
            .get_account(&account.id)
            .map_err(|error| self.api_error(error));
        let previous = match previous {
            Ok(previous) => previous,
            Err(error) => {
                let _ = session.engine.retire();
                return Err(error);
            }
        };
        // The owner set others while this connect was out: those are the newer ones.
        let set_meanwhile = self
            .ceilings_changed_at
            .get(&account.id)
            .is_some_and(|&at| at > epoch);
        if let (true, Some(previous)) = (set_meanwhile, &previous) {
            account.live_limits = previous.live_limits.clone();
        }
        if let Err(error) = self.engine().store().save_account_profile(&account) {
            let _ = session.engine.retire();
            return Err(self.api_error(error));
        }
        self.bump_session(&account.id);
        if let Err(error) = self.retire_exchange_session(&account.id) {
            let _ = session.engine.retire();
            // No new session registers, so the previous limits stay in force.
            if let Some(previous) = &previous {
                if let Err(restore) = self.engine().store().save_account_profile(previous) {
                    tracing::warn!(error = %self.redact(&restore.to_string()), "could not restore account limits after a failed reconnect");
                }
            }
            self.pause_after_failed_replacement(&account.id, &venue_name(&account.venue));
            self.invalidate(CONNECTED);
            return Err(self.api_error(error));
        }
        session.link.registered.store(true, Ordering::SeqCst);
        let engine = session.engine.clone();
        session
            .armed
            .store(session.environment == Environment::Demo, Ordering::SeqCst);
        self.exchanges.insert(account.id.clone(), session);
        let now = unix_ms();
        if let Some(vault) = remember {
            // Checked again: the vault may have been turned off or reset while OKX was
            // answering, and perhaps set up anew, with a password the box was not ticked for.
            let data_key = self.data_key().filter(|_| self.vault.generation == vault);
            let Some(data_key) = data_key else {
                return Err(ApiError::bad_request(
                    "Connected, but the key was not saved: the master password was removed meanwhile",
                ));
            };
            let sealed = seal(data_key, saved, &exchange_context(&account.id));
            mochi_store::save_sealed_exchange_credentials(
                self.connection(),
                &account.id,
                &sealed,
                now,
            )
            .map_err(|e| self.api_error(e))?;
        } else if self.data_key().is_some() {
            // While locked the save box cannot be ticked, so an unticked box is not a choice to
            // forget the key.
            mochi_store::delete_sealed_exchange_credentials(self.connection(), &account.id)
                .map_err(|e| self.api_error(e))?;
        }
        if account.initial_balance == "0" {
            account.initial_balance = engine.balance().map_err(|e| self.api_error(e))?.equity;
            self.engine()
                .store()
                .save_account_profile(&account)
                .map_err(|e| self.api_error(e))?;
        }
        self.invalidate(CONNECTED);
        Ok(account)
    }

    /// The old session is gone and no new one registered, so the account is disconnected.
    /// Its agents stop as on a disconnect; a later reconnect never restarts them unasked.
    /// A pause that fails stays owed, which keeps them unscheduled until it succeeds.
    fn pause_after_failed_replacement(&mut self, account_id: &str, exchange: &str) {
        match self.pause_account_agents(account_id, &format!("{exchange} disconnected")) {
            Ok(()) => {
                self.pause_owed.remove(account_id);
            }
            Err(error) => {
                tracing::warn!(error = %error.message(), "could not pause agents after a failed reconnect");
                self.pause_owed.insert(account_id.to_string());
            }
        }
    }

    /// Node's `disconnectExchange`. Also forgets saved credentials, so a disconnected account
    /// does not return on the next unlock.
    pub fn disconnect_exchange(&mut self, account_id: &str) -> Result<(), ApiError> {
        let reason = format!("{} disconnected", self.exchange_name_of(account_id));
        self.end_exchange_session(account_id, true, &reason)
    }

    /// How texts name the exchange `account_id` trades on. OKX when the account cannot be read:
    /// the only exchange before plugins, and a text is no reason to fail a disconnect.
    pub(super) fn exchange_name_of(&self, account_id: &str) -> String {
        self.exchanges
            .get(account_id)
            .map(|session| display_name(&session.exchange))
            .or_else(|| {
                let account = self.engine().store().get_account(account_id).ok()??;
                Some(venue_name(&account.venue))
            })
            .unwrap_or_else(|| display_name(&ExchangeId::okx()))
    }

    /// Ends the account's session and pauses its agents with `reason`. `forget_key` also deletes
    /// its saved key, as a disconnect does; a plugin being replaced or removed keeps it, so the
    /// account reconnects on the next unlock once its plugin is back.
    pub(super) fn end_exchange_session(
        &mut self,
        account_id: &str,
        forget_key: bool,
        reason: &str,
    ) -> Result<(), ApiError> {
        // First, before anything fallible: a connect still out must not undo this.
        self.bump_session(account_id);
        let finalized = self.retire_exchange_session(account_id);
        if forget_key {
            mochi_store::delete_sealed_exchange_credentials(self.connection(), account_id)
                .map_err(|e| self.api_error(e))?;
        }
        self.pause_account_agents(account_id, reason)?;
        // Every running agent is paused now, so no lost-sync pause is owed any more.
        self.pause_owed.remove(account_id);
        self.invalidate(&[Topic::Accounts, Topic::Orders, Topic::Exchange]);
        finalized.map_err(|error| self.api_error(error))
    }

    /// Node's `arm`, its checks in Node's order, and then that the owner typed the phrase for the
    /// session there is now: `session_id` is the one whose ceilings they were shown
    /// ([`ExchangeStatus::session_id`]). A request without it is refused too, since it could be
    /// about any ceilings; nothing but new risk waits on arming, so a refusal is the safe answer.
    pub fn arm(
        &mut self,
        account_id: &str,
        confirmation: &str,
        session_id: Option<&str>,
    ) -> Result<(), ApiError> {
        let Some(session) = self.exchanges.get(account_id) else {
            return Err(ApiError::bad_request("Connect this account first"));
        };
        if confirmation != ARM_PHRASE {
            return Err(ApiError::bad_request(format!("Type exactly: {ARM_PHRASE}")));
        }
        let Some(session_id) = session_id else {
            return Err(ApiError::bad_request(
                "This request does not say which connection to arm. Reload the page and try again, or send the account's sessionId from /api/exchange/status.",
            ));
        };
        if session_id != session.shown_id {
            return Err(ApiError::conflict(
                "This account was connected again, or its ceilings were changed, after they were shown to you. Check the ceilings it has now, then type the phrase again.",
            ));
        }
        if !session.engine.healthy() {
            return Err(ApiError::bad_request(format!(
                "Cannot arm until sync with {} succeeds",
                display_name(&session.exchange)
            )));
        }
        session.armed.store(true, Ordering::SeqCst);
        self.invalidate(&[Topic::Exchange]);
        Ok(())
    }

    /// Writes the ceilings the owner set for an exchange account, connected or not. `shown` are
    /// the ones the owner changed them from: when the account has others by now, nothing is
    /// written, so a page left open cannot undo a change it never showed.
    ///
    /// The phrase that armed a real account was typed for the ceilings of that moment, so while it
    /// is armed, letting more through takes the phrase again. Tightening never does. Every order
    /// reads the ceilings anew, so the next one meets these; orders and positions already on the
    /// exchange stay as they are.
    pub fn set_account_limits(
        &mut self,
        account_id: &str,
        limits: RiskSettings,
        shown: &RiskSettings,
        confirmation: Option<&str>,
    ) -> Result<(), ApiError> {
        let mut account = self.require_account(account_id)?;
        if account.venue == AccountVenue::Paper {
            return Err(ApiError::bad_request(
                "Only exchange accounts have ceilings.",
            ));
        }
        let current = account.live_limits.unwrap_or_else(default_live_limits);
        if current != *shown {
            return Err(ApiError::conflict(
                "This account's ceilings were changed after they were shown to you. Check the ceilings it has now, then make your change again.",
            ));
        }
        if limits == current {
            return Ok(());
        }
        if current.require_stop_loss && !limits.require_stop_loss {
            return Err(ApiError::bad_request(
                "New positions on an exchange account always need a stop loss.",
            ));
        }
        if account.venue.is_live()
            && self.is_armed(account_id)
            && loosens(&current, &limits)
            && confirmation != Some(ARM_PHRASE)
        {
            return Err(ApiError::bad_request(format!(
                "This account is armed, so raising a ceiling takes the phrase. Type exactly: {ARM_PHRASE}"
            )));
        }
        account.live_limits = Some(limits);
        self.engine()
            .store()
            .save_account_profile(&account)
            .map_err(|e| self.api_error(e))?;
        self.session_seq += 1;
        self.ceilings_changed_at
            .insert(account_id.to_string(), self.session_seq);
        // An arm dialog still open shows the old ceilings, so its phrase must not count for these.
        if let Some(session) = self.exchanges.get_mut(account_id) {
            session.shown_id = new_shown_id();
        }
        self.invalidate(&[Topic::Accounts, Topic::Exchange]);
        Ok(())
    }

    /// Node's `disarm`: real accounts only, since demo funds need no safety catch. Exits stay
    /// possible when disarmed.
    pub fn disarm(&mut self, account_id: Option<&str>) {
        for (id, session) in &self.exchanges {
            if account_id.is_some_and(|wanted| wanted != id) {
                continue;
            }
            // The venue is fixed for the session's life, so this needs no store read: a read that
            // failed would leave real money armed.
            if session.environment == Environment::Live {
                session.armed.store(false, Ordering::SeqCst);
            }
        }
        self.invalidate(&[Topic::Exchange]);
    }

    /// Disarms one account and pauses the Auto agents that could not trade any more.
    pub fn disarm_account(&mut self, id: &str) -> Result<(), ApiError> {
        // Cleared before the account lookup: an unreadable store must not leave it armed.
        self.disarm(Some(id));
        self.require_account(id)?;
        self.pause_disarmed_auto_agents(id)
    }

    /// After a disarm: an Auto agent on a disarmed real account would keep paying for AI calls
    /// whose orders are all refused, so it pauses and says why. Suggest agents place nothing and
    /// keep running.
    pub fn pause_disarmed_auto_agents(&mut self, account: &str) -> Result<(), ApiError> {
        if self.is_armed(account) {
            return Ok(());
        }
        let Some(real) = self
            .engine()
            .store()
            .get_account(account)
            .map_err(|e| self.api_error(e))?
            .filter(|a| a.venue.is_live())
        else {
            return Ok(());
        };
        let detail = format!("{} is not armed. Arm it to resume.", real.name);
        let mut first_error = None;
        for a in rows::list_agents(self.connection()).map_err(|e| self.api_error(e))? {
            if a.account_id == account && a.running && a.execution_mode == "AUTO" {
                if let Err(error) = self.pause_agent(&a.id, Some(detail.clone())) {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
    pub(super) fn is_armed(&self, account_id: &str) -> bool {
        self.exchanges
            .get(account_id)
            .is_some_and(|session| session.armed.load(Ordering::SeqCst))
    }

    /// Node's `assertCanRun`: an agent may only be scheduled on an exchange account that could
    /// accept its orders.
    pub fn assert_can_run(&self, agent: &rows::Agent) -> Result<(), ApiError> {
        let account = self
            .engine()
            .store()
            .get_account(&agent.account_id)
            .map_err(|e| self.api_error(e))?;
        let Some(account) = account.filter(|a| a.venue != AccountVenue::Paper) else {
            return Ok(());
        };
        let Some(session) = self.exchanges.get(&account.id) else {
            let exchange = exchange_of(&account.venue).map(|(exchange, _)| exchange);
            return Err(ApiError::bad_request(format!(
                "{} is not connected to {}",
                account.name,
                exchange.as_ref().map_or_else(String::new, display_name)
            )));
        };
        if !session.engine.healthy() {
            return Err(ApiError::bad_request(format!(
                "{} must sync with {} before its agents can start",
                account.name,
                display_name(&session.exchange)
            )));
        }
        // A suggestion places nothing, so analysis does not need real orders switched on.
        if agent.execution_mode == "AUTO" && !self.is_armed(&account.id) {
            return Err(ApiError::bad_request(format!(
                "{} is not armed. Arm it in Settings first.",
                account.name
            )));
        }
        Ok(())
    }

    /// Node's `assertCanExecuteSignal`, checked before a suggestion is used: an order refused
    /// later would burn its idempotency key. Exits need no arming, and neither does PROTECT:
    /// the OKX protection gate refuses, while disarmed, any change that adds risk.
    pub fn assert_can_execute_signal(&self, signal: &Value) -> Result<(), ApiError> {
        let account_id = signal["accountId"].as_str().unwrap_or_default();
        let account = self
            .engine()
            .store()
            .get_account(account_id)
            .map_err(|e| self.api_error(e))?;
        let agent = rows::get_agent(self.connection(), signal["agentId"].as_str().unwrap_or(""))
            .map_err(|e| self.api_error(e))?;
        // The runner expires mismatched suggestions before checking the execution venue.
        let Some(account) = account else {
            return Ok(());
        };
        if agent.map(|a| a.account_id).as_deref() != Some(account_id)
            || serde_json::to_value(account.source).ok().as_ref() != Some(&signal["source"])
        {
            return Ok(());
        }
        let action = signal["decision"]["action"].as_str();
        if !account.venue.is_live() || matches!(action, Some("CLOSE" | "PROTECT")) {
            return Ok(());
        }
        if !self.is_armed(&account.id) {
            return Err(ApiError::bad_request(format!(
                "{} is not armed. Arm it in Settings first.",
                account.name
            )));
        }
        Ok(())
    }

    /// Node's `exchangeStatuses()`: every exchange account, connected or not.
    pub fn exchange_statuses(&self) -> Result<Vec<ExchangeStatus>, ApiError> {
        let accounts = self
            .engine()
            .store()
            .list_accounts()
            .map_err(|e| self.api_error(e))?;
        let mut statuses = Vec::new();
        for account in accounts {
            if account.venue == AccountVenue::Paper {
                continue;
            }
            let saved = rows::has_sealed_exchange_credentials(self.connection(), &account.id)
                .map_err(|e| self.api_error(e))?;
            let session = self.exchanges.get(&account.id);
            let plugin = match exchange_of(&account.venue) {
                Some((exchange, _)) => self.plugin_state_view(&exchange),
                None => continue,
            };
            statuses.push(ExchangeStatus {
                account_id: account.id.clone(),
                name: account.name,
                venue: account.venue,
                connected: session.is_some(),
                saved,
                armed: self.is_armed(&account.id),
                healthy: session.is_some_and(|s| s.engine.healthy()),
                last_sync_at: session.and_then(|s| s.engine.last_sync()),
                error: session
                    .and_then(|s| s.engine.error())
                    .map(|error| self.redact(&error)),
                limits: account.live_limits.unwrap_or_else(default_live_limits),
                plugin,
                can_transfer: session.is_some_and(|s| s.can_transfer),
                permissions_unverified: session.is_some_and(|s| s.permissions_unverified),
                unprotected_fills: session
                    .map(|s| {
                        s.engine
                            .unprotected_fills()
                            .into_iter()
                            .map(|fill| UnprotectedFillView {
                                reason: self.redact(&fill.reason),
                                ..fill.into()
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                session_id: session.map(|s| s.shown_id.clone()),
            });
        }
        Ok(statuses)
    }

    /// Retry local finalization on the sync cadence even for disconnected accounts.
    /// The sessions to sync, with the number of this pass.
    pub(super) fn prepare_exchange_sync(&mut self) -> (u64, Vec<(String, Arc<ExchangeEngine>)>) {
        let pending: Vec<_> = self.retired_unsent_orders.keys().cloned().collect();
        for id in &pending {
            let _ = self.restore_retired_order(id);
        }
        let sessions = self
            .exchanges
            .iter()
            .map(|(id, session)| (id.clone(), session.engine.clone()))
            .collect();
        (self.agents.watch.next_pass(), sessions)
    }
}

#[cfg(test)]
mod key_refusal_tests {
    use mochi_exchange::venue::{AccountModeIssue, VenueAccountConfig};

    use mochi_decimal::Dec;
    use mochi_domain::Environment;

    use super::{
        key_refusal, key_warnings, permissions_unverified_warning, sub_account_master, Bracket,
        TRANSFER_WARNING,
    };

    /// The web shows these texts on the account row from its own copies
    /// (`TRANSFER_WARNING` and `permissionsUnverifiedWarning` in apps/web/src/components/ExchangeCard.tsx,
    /// pinned to the same literals by apps/web/test/binance-connect.test.tsx), so a change here
    /// must change them too.
    #[test]
    fn web_copied_texts_are_pinned() {
        assert_eq!(
            TRANSFER_WARNING,
            "This key can transfer funds out of this account. MochiPrep never transfers, but anyone holding the key could."
        );
        assert_eq!(
            permissions_unverified_warning("Binance"),
            "Binance Demo cannot report this key's permissions. Demo funds are not real."
        );
    }

    fn ok() -> VenueAccountConfig {
        VenueAccountConfig {
            uid: Some("1".into()),
            master_uid: None,
            can_withdraw: false,
            can_trade: true,
            one_way_mode: true,
            account_mode_ok: true,
            can_transfer: false,
            account_mode_issue: None,
            permissions_unverified: false,
        }
    }

    #[test]
    fn withdraw_is_refused() {
        let config = VenueAccountConfig {
            can_withdraw: true,
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "OKX", Environment::Live).as_deref(),
            Some("This API key has withdrawal permission. Create a key without it.")
        );
    }

    #[test]
    fn no_trade_is_refused() {
        let config = VenueAccountConfig {
            can_trade: false,
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "OKX", Environment::Live).as_deref(),
            Some("This API key has no trade permission.")
        );
    }

    #[test]
    fn hedge_mode_is_refused() {
        let config = VenueAccountConfig {
            one_way_mode: false,
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "OKX", Environment::Live).as_deref(),
            Some("Set OKX position mode to one-way (net) first. MochiPrep does not support hedge mode.")
        );
    }

    #[test]
    fn spot_mode_is_refused() {
        let config = VenueAccountConfig {
            account_mode_ok: false,
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "OKX", Environment::Live).as_deref(),
            Some("This OKX account is in Spot mode, which cannot trade perpetuals. Switch it to Futures mode.")
        );
    }

    #[test]
    fn a_good_key_is_not_refused() {
        assert_eq!(key_refusal(&ok(), "OKX", Environment::Live), None);
    }

    #[test]
    fn an_account_mode_issue_picks_the_cores_text() {
        let config = VenueAccountConfig {
            account_mode_ok: false,
            account_mode_issue: Some(AccountModeIssue::NotUnified),
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "Bybit", Environment::Live).as_deref(),
            Some("This Bybit account is not a Unified Trading Account. MochiPrep trades Bybit perpetuals only in a Unified Trading Account.")
        );
        let config = VenueAccountConfig {
            account_mode_ok: false,
            account_mode_issue: Some(AccountModeIssue::NotIsolatedMargin),
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "Bybit", Environment::Live).as_deref(),
            Some("Set this Bybit account's margin mode to Isolated Margin first. MochiPrep does not support cross or portfolio margin on Bybit.")
        );
        // An issue named is refused even if the mode was also called fine.
        let config = VenueAccountConfig {
            account_mode_issue: Some(AccountModeIssue::NotIsolatedMargin),
            ..ok()
        };
        assert!(key_refusal(&config, "Bybit", Environment::Live).is_some());
    }

    #[test]
    fn only_a_transfer_key_warns() {
        assert!(key_warnings(&ok(), "Bybit").is_empty());
        let config = VenueAccountConfig {
            can_transfer: true,
            ..ok()
        };
        assert_eq!(
            key_warnings(&config, "Bybit"),
            vec![TRANSFER_WARNING.to_string()]
        );
    }

    #[test]
    fn withdraw_is_checked_before_trade() {
        let config = VenueAccountConfig {
            can_withdraw: true,
            can_trade: false,
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "OKX", Environment::Live).as_deref(),
            Some("This API key has withdrawal permission. Create a key without it.")
        );
    }

    #[test]
    fn binance_account_modes_pick_the_cores_texts() {
        let config = VenueAccountConfig {
            account_mode_ok: false,
            account_mode_issue: Some(AccountModeIssue::MultiAssets),
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "Binance", Environment::Demo).as_deref(),
            Some("Turn off Multi-Assets Mode on this Binance futures account first. MochiPrep trades Binance perpetuals only in Single-Asset Mode with isolated margin.")
        );
        let config = VenueAccountConfig {
            account_mode_ok: false,
            account_mode_issue: Some(AccountModeIssue::PortfolioMargin),
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "Binance", Environment::Live).as_deref(),
            Some("This Binance account uses Portfolio Margin. MochiPrep trades Binance perpetuals only in a classic USDⓈ-M futures account.")
        );
    }

    /// Unread permissions are refused on a live key whatever else the plugin said, and only
    /// warned about on a Demo one.
    #[test]
    fn unverified_permissions_refuse_live_and_warn_on_demo() {
        let config = VenueAccountConfig {
            permissions_unverified: true,
            ..ok()
        };
        assert_eq!(
            key_refusal(&config, "Binance", Environment::Live).as_deref(),
            Some("Binance did not report this key's permissions. MochiPrep connects a live key only when it can check that the key cannot withdraw.")
        );
        assert_eq!(key_refusal(&config, "Binance", Environment::Demo), None);
        assert_eq!(
            key_warnings(&config, "Binance"),
            vec![
                "Binance Demo cannot report this key's permissions. Demo funds are not real."
                    .to_string()
            ]
        );
        // Checked before anything else on live: even a key also called able to withdraw gets
        // this text, and a Demo key that can withdraw is still refused for it.
        let config = VenueAccountConfig {
            permissions_unverified: true,
            can_withdraw: true,
            ..ok()
        };
        assert!(key_refusal(&config, "Binance", Environment::Live)
            .unwrap()
            .starts_with("Binance did not report"));
        assert_eq!(
            key_refusal(&config, "Binance", Environment::Demo).as_deref(),
            Some("This API key has withdrawal permission. Create a key without it.")
        );
    }

    fn master_of(uid: &str, master: Option<&str>) -> Option<String> {
        sub_account_master(&VenueAccountConfig {
            uid: Some(uid.into()),
            master_uid: master.map(Into::into),
            ..ok()
        })
    }

    #[test]
    fn a_sub_account_keeps_its_main_accounts_uid() {
        assert_eq!(master_of("1", Some("900")), Some("900".to_string()));
        assert_eq!(master_of("1", Some("a-B_9")), Some("a-B_9".to_string()));
        let longest = "a".repeat(64);
        assert_eq!(master_of("1", Some(&longest)), Some(longest));
    }

    #[test]
    fn anything_else_is_no_main_account() {
        // A main account reports its own uid as its main uid.
        assert_eq!(master_of("1", Some("1")), None);
        assert_eq!(master_of("1", Some("")), None);
        assert_eq!(master_of("1", None), None);
        assert_eq!(master_of("1", Some("a b")), None);
        assert_eq!(master_of("1", Some("<b>")), None);
        assert_eq!(master_of("1", Some(&"a".repeat(65))), None);
    }

    /// Two accounts' brackets for one pair keep the lower leverage and the higher rate.
    #[test]
    fn brackets_keep_the_stricter_values() {
        let bracket = |leverage: Option<u32>, rate: Option<&str>| Bracket {
            max_leverage: leverage,
            maintenance_margin_rate: rate.map(|rate| Dec::parse(rate).unwrap()),
        };
        let merged = bracket(Some(125), Some("0.004")).stricter(&bracket(Some(75), Some("0.0065")));
        assert_eq!(merged.max_leverage, Some(75));
        assert_eq!(merged.maintenance_margin_rate.unwrap().to_fixed(), "0.0065");
        let merged = bracket(Some(20), Some("0.01")).stricter(&bracket(Some(50), Some("0.005")));
        assert_eq!(merged.max_leverage, Some(20));
        assert_eq!(merged.maintenance_margin_rate.unwrap().to_fixed(), "0.01");
        // A value only one account reported is kept.
        let merged = bracket(None, Some("0.01")).stricter(&bracket(Some(50), None));
        assert_eq!(merged.max_leverage, Some(50));
        assert_eq!(merged.maintenance_margin_rate.unwrap().to_fixed(), "0.01");
    }
}
