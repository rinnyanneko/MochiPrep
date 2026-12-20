//! The official plugin catalog: `plugins.json`, published with each release and signed by the
//! official key, names every official plugin and its package for each target triple.
//!
//! `GET /api/exchange-plugins` lists what it offers this computer, `POST
//! /api/exchange-plugins/install {id}` installs from it, and at startup the official OKX plugin
//! is installed from it once for an owner who has OKX accounts from before plugins existed. A
//! catalog install is an install of an official package: the same checks and the same
//! `install_now` as an upload, so disarming, disconnecting, the live feed and the records follow
//! it the same way.
//!
//! Integration plugins have a catalog of their own, `integrations.json`, read the same way: `GET
//! /api/integrations/catalog` lists it and `POST /api/integrations/install {id}` hands a package
//! from it to the same checks as an upload (`runtime/integrations/manage.rs`).
//!
//! Nothing in a catalog is read before its signature verifies under the official key. Only
//! `https://` addresses are fetched, redirects included, and a package's sha256 must equal the
//! catalog's before the package is parsed. Offline (`MOCHIPREP_OFFLINE=1`) there is no catalog
//! and nothing is downloaded.

use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use futures_util::FutureExt;
use mochi_core::paper::PaperStore;
use mochi_domain::{ExchangeId, Topic};
use mochi_plugin_host::install::InstallerOf;
use mochi_plugin_host::package::{PackageOf, PackagedManifest, Trust, VerifiedPackageOf, TARGET};
use mochi_plugin_host::Installer;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::{Host, Url};

use super::execution::exchange_of;
use super::plugins::{
    blocking, display_name, exchange_id, no_plugins_folder, CatalogEntry, CatalogView, InstallAs,
    InstalledPluginView, PluginListView, PluginStatus,
};
use super::{internal_error, Runtime, RuntimeHandle};
use crate::error::ApiError;
use crate::routes::plugins::UPLOAD_LIMIT;
use crate::validate::PluginInstallInput;

/// The catalog of the latest release. Its signature is at the same address plus `.minisig`.
pub const CATALOG_URL: &str =
    "https://github.com/rinnyanneko/MochiPrep/releases/latest/download/plugins.json";
/// The integration plugins' catalog of the latest release, signed the same way.
pub const INTEGRATION_CATALOG_URL: &str =
    "https://github.com/rinnyanneko/MochiPrep/releases/latest/download/integrations.json";
/// What the catalog says offline, where nothing is fetched.
pub const CATALOG_OFFLINE_TEXT: &str = "The plugin catalog is turned off (MOCHIPREP_OFFLINE=1)";

/// The only catalog format this build reads.
const CATALOG_FORMAT: u64 = 1;
const CATALOG_LIMIT: u64 = 1024 * 1024;
/// A minisign signature text is a few hundred bytes.
const SIGNATURE_LIMIT: u64 = 16 * 1024;
/// The same limit as an upload.
const PACKAGE_LIMIT: u64 = UPLOAD_LIMIT as u64;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// A download that sends nothing for this long is given up.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(30);
/// 64 MiB at about 1 Mbit/s.
const PACKAGE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// GitHub's release downloads redirect once, to their storage.
const MAX_REDIRECTS: usize = 5;
/// How long a fetched listing is shown before the list fetches it again. A failure is kept for
/// less, so it clears soon, but the list never fetches on every refresh.
const KEEP_LISTING: Duration = Duration::from_secs(60 * 60);
const KEEP_FAILURE: Duration = Duration::from_secs(60);
/// How long refusing a pair waits to learn whether a newer plugin is out.
const REFUSAL_WAIT: Duration = Duration::from_secs(5);

/// Set when the owner removes the OKX plugin. The startup install exists for owners upgrading
/// from before plugins, and a removal says they no longer want it, so it must not come back on
/// the next start. Installing it by hand still works.
pub(super) const OKX_REMOVED_KEY: &str = "plugins.okx.removedByOwner";

const BAD_SIGNATURE: &str = "The plugin catalog's signature does not verify";
const NOT_READABLE: &str = "The plugin catalog is not readable";

/// One official plugin as the catalog lists it. Unknown fields are allowed: the format number
/// says when a change is not one an older build can ignore.
#[derive(Debug, Clone, Deserialize)]
pub struct CatalogPlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub protocol_version: u32,
    /// By target triple.
    pub targets: BTreeMap<String, CatalogTarget>,
}

/// One target's package.
#[derive(Debug, Clone, Deserialize)]
pub struct CatalogTarget {
    pub url: String,
    pub sha256: String,
}

#[derive(Deserialize)]
struct CatalogFile {
    plugins: Vec<CatalogPlugin>,
}

type Listing = Result<Arc<Vec<CatalogPlugin>>, String>;

/// Where the catalog is fetched from, and the last listing fetched. Cheap to clone.
#[derive(Clone)]
pub struct Catalog {
    inner: Arc<Inner>,
}

struct Inner {
    url: String,
    /// Tests serve the catalog over plain HTTP on loopback; nothing else ever is.
    loopback_http: bool,
    client: reqwest::Client,
    /// Locked while a fetch is out, so concurrent lists share one fetch.
    listing: Mutex<Option<(Instant, Listing)>>,
}

impl Catalog {
    /// The catalog of this build's channel: the Dev one in a Dev build, else [`CATALOG_URL`].
    pub fn official() -> Catalog {
        let url = crate::dev_catalog_url("plugins.json").unwrap_or_else(|| CATALOG_URL.to_string());
        Catalog::build(url, false)
    }

    /// As [`Catalog::official`], of integration plugins: else [`INTEGRATION_CATALOG_URL`].
    pub fn integrations() -> Catalog {
        let url = crate::dev_catalog_url("integrations.json")
            .unwrap_or_else(|| INTEGRATION_CATALOG_URL.to_string());
        Catalog::build(url, false)
    }

    /// A test's catalog at `url`, which may also be `http://` on a loopback address, as may the
    /// packages it lists.
    #[cfg(feature = "test-seams")]
    pub fn for_test(url: impl Into<String>) -> Catalog {
        Catalog::build(url.into(), true)
    }

    fn build(url: String, loopback_http: bool) -> Catalog {
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error(Refused("it redirects too often"))
            } else if !fetchable(attempt.url(), loopback_http) {
                attempt.error(Refused("only https:// addresses are fetched"))
            } else {
                attempt.follow()
            }
        });
        let client = reqwest::Client::builder()
            .use_preconfigured_tls((*mochi_market::news::tls_config()).clone())
            // As the news feeds: no proxy from the environment.
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .redirect(policy)
            .build()
            .expect("an HTTP client with a preconfigured TLS config always builds");
        Catalog {
            inner: Arc::new(Inner {
                url,
                loopback_http,
                client,
                listing: Mutex::new(None),
            }),
        }
    }

    /// The catalog, fetched again once the last listing is old.
    async fn listing<M: PackagedManifest>(&self, installer: &InstallerOf<M>) -> Listing {
        let mut cached = self.inner.listing.lock().await;
        if let Some((at, listing)) = &*cached {
            let keep = if listing.is_ok() {
                KEEP_LISTING
            } else {
                KEEP_FAILURE
            };
            if at.elapsed() < keep {
                return listing.clone();
            }
        }
        let listing = self.fetch_listing(installer).await.map(Arc::new);
        *cached = Some((Instant::now(), listing.clone()));
        listing
    }

    /// The catalog fetched now, for an install: the owner retrying after a failure means it.
    async fn fresh_listing<M: PackagedManifest>(&self, installer: &InstallerOf<M>) -> Listing {
        let mut cached = self.inner.listing.lock().await;
        let listing = self.fetch_listing(installer).await.map(Arc::new);
        *cached = Some((Instant::now(), listing.clone()));
        listing
    }

    async fn fetch_listing<M: PackagedManifest>(
        &self,
        installer: &InstallerOf<M>,
    ) -> Result<Vec<CatalogPlugin>, String> {
        let url = &self.inner.url;
        let bytes = self
            .get(url, CATALOG_LIMIT, CATALOG_TIMEOUT, "the plugin catalog")
            .await?;
        let signature = self
            .get(
                &format!("{url}.minisig"),
                SIGNATURE_LIMIT,
                CATALOG_TIMEOUT,
                "the plugin catalog's signature",
            )
            .await?;
        let signature = String::from_utf8(signature).map_err(|_| BAD_SIGNATURE.to_string())?;
        installer
            .check_official_signature(&bytes, &signature)
            .map_err(|_| BAD_SIGNATURE.to_string())?;
        parse_catalog(&bytes)
    }

    /// What this catalog offers this computer, or why it could not be read.
    pub(super) async fn view<M: PackagedManifest>(
        catalog: Option<Catalog>,
        installer: Option<Arc<InstallerOf<M>>>,
    ) -> CatalogView {
        let listing = match (catalog, installer) {
            (None, _) => Err(CATALOG_OFFLINE_TEXT.to_string()),
            (Some(_), None) => Err(no_plugins_folder().message().to_string()),
            (Some(catalog), Some(installer)) => catalog.listing(&installer).await,
        };
        match listing {
            Ok(plugins) => CatalogView {
                available: available(&plugins, M::PROTOCOL),
                error: None,
            },
            Err(error) => CatalogView {
                available: Vec::new(),
                error: Some(error),
            },
        }
    }

    /// Plugin `id`'s package for this computer, checked as an official upload is. `name` is what
    /// errors call it; `None`: as the catalog does. `version`: the one the owner agreed to, when
    /// another one in the catalog is to be refused.
    pub(super) async fn fetch<M: PackagedManifest>(
        &self,
        installer: Arc<InstallerOf<M>>,
        id: &str,
        name: Option<&str>,
        version: Option<String>,
    ) -> Result<(VerifiedPackageOf<M>, Bytes), ApiError> {
        let plugins = self
            .fresh_listing(&installer)
            .await
            .map_err(ApiError::bad_request)?;
        let listed = plugins.iter().find(|plugin| plugin.id == id);
        let name = name
            .or(listed.map(|plugin| plugin.name.as_str()))
            .unwrap_or(id)
            .to_string();
        let (offered, target) =
            package_for(&plugins, id, &name, M::PROTOCOL).map_err(ApiError::bad_request)?;
        if version.is_some_and(|version| version != offered) {
            return Err(ApiError::conflict(format!(
                "The plugin catalog now has version {offered} of the {name} plugin. Nothing was \
                 changed. Check the new version and try again."
            )));
        }
        let bytes = self
            .download(target, &name)
            .await
            .map_err(ApiError::bad_request)?;
        let bytes = Bytes::from(bytes);
        let verified = blocking({
            let (bytes, id, offered) = (bytes.clone(), id.to_string(), offered.to_string());
            move || verify_package(&installer, &bytes, &id, &offered, &name)
        })
        .await?
        .map_err(ApiError::bad_request)?;
        Ok((verified, bytes))
    }

    /// `target`'s package, once its sha256 is the catalog's.
    async fn download(&self, target: &CatalogTarget, name: &str) -> Result<Vec<u8>, String> {
        let expected = target.sha256.to_ascii_lowercase();
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "The plugin catalog has no valid sha256 for the {name} plugin"
            ));
        }
        let bytes = self
            .get(
                &target.url,
                PACKAGE_LIMIT,
                PACKAGE_TIMEOUT,
                &format!("the {name} plugin"),
            )
            .await?;
        if hex(&Sha256::digest(&bytes)) != expected {
            return Err(format!(
                "The downloaded {name} plugin does not match the plugin catalog"
            ));
        }
        Ok(bytes)
    }

    /// The body at `url`, at most `limit` bytes. `what` names it in the error.
    async fn get(
        &self,
        url: &str,
        limit: u64,
        timeout: Duration,
        what: &str,
    ) -> Result<Vec<u8>, String> {
        let cannot = |why: &str| format!("Could not download {what}: {why}");
        let url = Url::parse(url).map_err(|_| cannot("its address is not valid"))?;
        if !fetchable(&url, self.inner.loopback_http) {
            return Err(cannot("only https:// addresses are fetched"));
        }
        let mut response = self
            .inner
            .client
            .get(url)
            .timeout(timeout)
            .send()
            .await
            .map_err(|error| cannot(&why_failed(&error)))?;
        let status = response.status();
        if !status.is_success() {
            return Err(cannot(&format!("the server answered {status}")));
        }
        let too_large = || cannot(&format!("it is larger than {} KiB", limit / 1024));
        if response
            .content_length()
            .is_some_and(|length| length > limit)
        {
            return Err(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| cannot(&why_failed(&error)))?
        {
            if (body.len() + chunk.len()) as u64 > limit {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// A download refused before or during a redirect, with why.
#[derive(Debug)]
struct Refused(&'static str);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl StdError for Refused {}

/// A short reason, never the error's own text, which names the address.
fn why_failed(error: &reqwest::Error) -> String {
    let mut source: Option<&(dyn StdError + 'static)> = Some(error);
    while let Some(current) = source {
        if let Some(refused) = current.downcast_ref::<Refused>() {
            return refused.0.to_string();
        }
        source = current.source();
    }
    if error.is_timeout() {
        "it took too long".to_string()
    } else if error.is_connect() {
        "could not connect".to_string()
    } else {
        "the connection failed".to_string()
    }
}

/// `https://`, or plain HTTP to a loopback address when a test allows it.
fn fetchable(url: &Url, loopback_http: bool) -> bool {
    match url.scheme() {
        "https" => true,
        "http" if loopback_http => match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        },
        _ => false,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The catalog's plugins. The format is read on its own first, so a newer catalog says so.
fn parse_catalog(bytes: &[u8]) -> Result<Vec<CatalogPlugin>, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| NOT_READABLE.to_string())?;
    let format = value
        .get("format")
        .and_then(Value::as_u64)
        .ok_or_else(|| NOT_READABLE.to_string())?;
    if format != CATALOG_FORMAT {
        return Err(format!(
            "The plugin catalog format {format} is not supported. Update MochiPrep."
        ));
    }
    let file: CatalogFile = serde_json::from_value(value).map_err(|_| NOT_READABLE.to_string())?;
    Ok(file.plugins)
}

/// What the catalog offers this computer: plugins with a package for this build's target that
/// speak its `protocol`.
fn available(plugins: &[CatalogPlugin], protocol: u32) -> Vec<CatalogEntry> {
    plugins
        .iter()
        .filter(|plugin| plugin.protocol_version == protocol && plugin.targets.contains_key(TARGET))
        .map(|plugin| CatalogEntry {
            id: plugin.id.clone(),
            name: plugin.name.clone(),
            version: plugin.version.clone(),
        })
        .collect()
}

/// Plugin `id`'s package for this computer. A plugin not built for this target is missing;
/// another target's package is never used.
fn package_for<'a>(
    plugins: &'a [CatalogPlugin],
    id: &str,
    name: &str,
    protocol: u32,
) -> Result<(&'a str, &'a CatalogTarget), String> {
    let plugin = plugins
        .iter()
        .find(|plugin| plugin.id == id)
        .ok_or_else(|| format!("The plugin catalog has no {name} plugin"))?;
    let target = plugin.targets.get(TARGET).ok_or_else(|| {
        format!("The plugin catalog has no {name} plugin for this computer ({TARGET})")
    })?;
    if plugin.protocol_version != protocol {
        return Err(format!(
            "The {name} plugin in the catalog speaks protocol version {}, and MochiPrep speaks \
             version {protocol}. Update MochiPrep.",
            plugin.protocol_version
        ));
    }
    Ok((&plugin.version, target))
}

/// A downloaded package, checked as an official upload is, that is plugin `id` at the
/// `offered` version.
fn verify_package<M: PackagedManifest>(
    installer: &InstallerOf<M>,
    bytes: &[u8],
    id: &str,
    offered: &str,
    name: &str,
) -> Result<VerifiedPackageOf<M>, String> {
    let package = PackageOf::<M>::parse(bytes).map_err(|error| error.to_string())?;
    let verified = installer
        .verify(&package, Trust::Official)
        .map_err(|error| error.to_string())?;
    if verified.manifest().id() != id {
        return Err(format!(
            "The plugin catalog's {name} package holds another plugin"
        ));
    }
    let version = verified.manifest().version();
    if version != offered {
        return Err(format!(
            "The plugin catalog lists version {offered} of the {name} plugin, but its package is \
             version {version}"
        ));
    }
    Ok(verified)
}

/// A catalog install under way: the catalog, the installer, the exchange, and whether nothing of
/// its plugin was installed when it began.
type CatalogStart = (Catalog, Arc<Installer>, ExchangeId, bool);

impl Runtime {
    /// Starts a catalog install of plugin `id`, refusing a second one of the same plugin. The
    /// flag says whether nothing of it was installed when it began.
    ///
    /// The startup install (`startup`) decides here, in the step that begins it, whether it is
    /// still wanted: `None` when it is not, so a plugin installed just before is never replaced.
    fn begin_catalog_install(
        &mut self,
        id: &str,
        startup: bool,
    ) -> Result<Option<CatalogStart>, ApiError> {
        if startup && !self.wants_okx_from_catalog() {
            return Ok(None);
        }
        let catalog = self
            .catalog
            .clone()
            .ok_or_else(|| ApiError::bad_request(CATALOG_OFFLINE_TEXT))?;
        let installer = self.plugins.installer().ok_or_else(no_plugins_folder)?;
        let exchange = exchange_id(id)?;
        let absent = !self.plugin_present(exchange.as_str())?;
        if !self.catalog_installs.insert(exchange.clone()) {
            return Err(ApiError::conflict(format!(
                "The {} plugin is being installed. Try again when that is done.",
                display_name(&exchange)
            )));
        }
        Ok(Some((catalog, installer, exchange, absent)))
    }

    /// Ends a catalog install, keeping why it failed for the list to show.
    fn finish_catalog_install(&mut self, exchange: &ExchangeId, problem: Option<String>) {
        self.catalog_installs.remove(exchange);
        match problem {
            Some(problem) => {
                let problem = self.redact(&problem);
                self.catalog_problems.insert(exchange.clone(), problem);
            }
            None => {
                self.catalog_problems.remove(exchange);
            }
        }
        self.invalidate(&[Topic::Exchange]);
    }

    /// Whether the owner ever removed the OKX plugin. An unreadable marker counts as removed:
    /// installing what the owner removed is the worse mistake, and the list still offers the
    /// install.
    pub(super) fn okx_removed_by_owner(&self) -> bool {
        !matches!(
            mochi_store::get_setting::<bool>(self.connection(), OKX_REMOVED_KEY),
            Ok(None | Some(false))
        )
    }

    /// Whether to install the official OKX plugin at startup: there is a catalog and a plugins
    /// folder, the owner has OKX accounts, no OKX plugin is installed, approved or not, and the
    /// owner never removed one.
    fn wants_okx_from_catalog(&self) -> bool {
        let okx = ExchangeId::okx();
        if self.catalog.is_none()
            || self.plugins.installer().is_none()
            || self.plugins.state(&okx) != PluginStatus::NotInstalled
        {
            return false;
        }
        let Ok(records) = mochi_store::plugins(self.connection()) else {
            return false;
        };
        if records.iter().any(|record| record.id == okx.as_str()) {
            return false;
        }
        if self.okx_removed_by_owner() {
            return false;
        }
        let Ok(accounts) = self.engine().store().list_accounts() else {
            return false;
        };
        accounts
            .iter()
            .any(|account| exchange_of(&account.venue).is_some_and(|(e, _)| e == okx))
    }
}

impl RuntimeHandle {
    /// `GET /api/exchange-plugins`, with the catalog fetched first when it is not fresh.
    pub async fn plugin_list(&self) -> Result<PluginListView, ApiError> {
        let (catalog, installer) = self
            .call(|r| (r.catalog.clone(), r.plugins.installer()))
            .await?;
        let catalog = Catalog::view(catalog, installer).await;
        self.call(move |r| r.plugin_list(catalog)).await?
    }

    /// Why `exchange` has no `symbol` to add. The catalog is asked only for as long as a refusal
    /// may wait: without it the text names no newer plugin.
    pub async fn unlisted(&self, exchange: ExchangeId, symbol: String) -> ApiError {
        let text = async {
            let (catalog, installer) = self
                .call(|r| (r.catalog.clone(), r.plugins.installer()))
                .await?;
            let offered = match (catalog, installer) {
                (Some(catalog), Some(installer)) => {
                    tokio::time::timeout(REFUSAL_WAIT, catalog.listing(&installer))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .map(|plugins| available(&plugins, mochi_plugin_protocol::PROTOCOL_VERSION))
                }
                _ => None,
            };
            self.call(move |r| r.unlisted_text(&exchange, &symbol, &offered.unwrap_or_default()))
                .await?
        };
        match text.await {
            Ok(text) => ApiError::bad_request(text),
            Err(error) => error,
        }
    }

    /// `POST /api/exchange-plugins/install`: downloads plugin `id` for this computer from the
    /// catalog and installs it as an official upload. A failure is kept for the list. An update
    /// names what the owner agreed to, and is refused once that is no longer what would happen.
    pub async fn install_from_catalog(
        &self,
        input: PluginInstallInput,
    ) -> Result<InstalledPluginView, ApiError> {
        self.catalog_install(input, false)
            .await?
            .ok_or_else(internal_error)
    }

    /// A catalog install; `None` when it is the startup install and no longer wanted.
    ///
    /// Runs as its own task, as an upload's install does, so it always finishes.
    async fn catalog_install(
        &self,
        input: PluginInstallInput,
        startup: bool,
    ) -> Result<Option<InstalledPluginView>, ApiError> {
        let PluginInstallInput {
            id,
            version,
            replaces,
        } = input;
        let Some((catalog, installer, exchange, absent)) = self
            .call(move |r| r.begin_catalog_install(&id, startup))
            .await??
        else {
            return Ok(None);
        };
        let handle = self.clone();
        tokio::spawn(async move {
            // One that began with nothing installed (the startup install always does) stays that
            // way: a plugin the owner installed during the download is never replaced.
            let install = InstallAs {
                only_if_absent: absent && replaces.is_none(),
                unless_removed: startup,
                replaces,
                ..InstallAs::default()
            };
            let install =
                handle.catalog_install_now(catalog, installer, exchange.clone(), version, install);
            let result = AssertUnwindSafe(install)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(internal_error()));
            let problem = result.as_ref().err().map(|e| e.message().to_string());
            let _ = handle
                .call(move |r| r.finish_catalog_install(&exchange, problem))
                .await;
            result.map(Some)
        })
        .await
        .unwrap_or_else(|_| Err(internal_error()))
    }

    async fn catalog_install_now(
        &self,
        catalog: Catalog,
        installer: Arc<Installer>,
        exchange: ExchangeId,
        version: Option<String>,
        install: InstallAs,
    ) -> Result<InstalledPluginView, ApiError> {
        let name = display_name(&exchange);
        let (verified, bytes) = catalog
            .fetch(installer, exchange.as_str(), Some(&name), version)
            .await?;
        self.install_plugin(verified, bytes, install).await
    }

    /// Installs the official OKX plugin from the catalog once, when the owner has OKX accounts
    /// from before plugins and none is installed. A failure is kept for the list, where
    /// installing from the catalog is the retry; this never retries on its own.
    pub(super) async fn install_okx_on_upgrade(&self) {
        #[cfg(feature = "test-seams")]
        self.pass_gate(|hooks| hooks.startup_gate.take()).await;
        // Whether it is wanted is decided in the step that begins it: an owner's upload landing
        // between a separate check and the begin would otherwise be replaced.
        match self
            .catalog_install(
                PluginInstallInput {
                    id: ExchangeId::okx().as_str().to_string(),
                    version: None,
                    replaces: None,
                },
                true,
            )
            .await
        {
            Ok(Some(_)) => {
                tracing::info!("installed the official OKX plugin from the plugin catalog")
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(
                error = %error.message(),
                "could not install the official OKX plugin from the plugin catalog"
            ),
        }
    }

    /// Waits for the startup install of the OKX plugin to be done, or skipped.
    #[cfg(feature = "test-seams")]
    #[doc(hidden)]
    pub async fn startup_install_for_test(&self) {
        if let Ok(Some(task)) = self.call(|r| r.startup_install.take()).await {
            let _ = task.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use mochi_plugin_protocol::PROTOCOL_VERSION as PROTOCOL;

    fn plugin(targets: &[&str], protocol_version: u32) -> CatalogPlugin {
        CatalogPlugin {
            id: "okx".into(),
            name: "OKX".into(),
            version: "1.0.0".into(),
            protocol_version,
            targets: targets
                .iter()
                .map(|target| {
                    (
                        target.to_string(),
                        CatalogTarget {
                            url: format!("https://example.com/okx-{target}.mochiplugin"),
                            sha256: "0".repeat(64),
                        },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn only_https_is_fetched() {
        let url = |text: &str| Url::parse(text).unwrap();
        assert!(fetchable(&url("https://github.com/x"), false));
        assert!(!fetchable(&url("http://github.com/x"), false));
        assert!(!fetchable(&url("http://127.0.0.1:1/x"), false));
        assert!(!fetchable(&url("file:///etc/passwd"), true));
        // A test's loopback server, and only loopback.
        assert!(fetchable(&url("http://127.0.0.1:1/x"), true));
        assert!(fetchable(&url("http://[::1]:1/x"), true));
        assert!(!fetchable(&url("http://localhost:1/x"), true));
        assert!(!fetchable(&url("http://example.com/x"), true));
    }

    #[test]
    fn another_targets_package_is_never_used() {
        let plugins = [plugin(&["some-other-target"], PROTOCOL)];
        assert_eq!(
            package_for(&plugins, "okx", "OKX", PROTOCOL).unwrap_err(),
            format!("The plugin catalog has no OKX plugin for this computer ({TARGET})")
        );
        assert!(available(&plugins, PROTOCOL).is_empty());
        assert_eq!(
            package_for(&plugins, "bybit", "BYBIT", PROTOCOL).unwrap_err(),
            "The plugin catalog has no BYBIT plugin"
        );
    }

    #[test]
    fn another_protocol_is_refused() {
        let plugins = [plugin(&[TARGET], PROTOCOL + 1)];
        assert!(package_for(&plugins, "okx", "OKX", PROTOCOL)
            .unwrap_err()
            .contains("speaks protocol version"));
        assert!(available(&plugins, PROTOCOL).is_empty());
        let plugins = [plugin(&[TARGET], PROTOCOL)];
        assert!(package_for(&plugins, "okx", "OKX", PROTOCOL).is_ok());
        assert_eq!(available(&plugins, PROTOCOL).len(), 1);
    }

    #[test]
    fn a_newer_format_says_so() {
        assert_eq!(
            parse_catalog(br#"{"format":2,"plugins":[]}"#).unwrap_err(),
            "The plugin catalog format 2 is not supported. Update MochiPrep."
        );
        assert_eq!(parse_catalog(b"[]").unwrap_err(), NOT_READABLE);
        assert!(parse_catalog(br#"{"format":1,"plugins":[]}"#)
            .unwrap()
            .is_empty());
    }
}
