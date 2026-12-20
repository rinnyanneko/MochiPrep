//! A `.mochiplugin` package and its signature check.
//!
//! A package is one JSON object, `{format: 1, manifest, signature, publisher_key, executable}`:
//! `manifest` is the manifest text the minisign `signature` covers byte for byte, `publisher_key`
//! the minisign public key text the publisher names, and `executable` the program in base64. The
//! manifest carries the executable's sha256 and the target triple it was built for, so checking
//! the signature over the manifest covers the executable too. `scripts/plugin-package.mjs` writes
//! packages.
//!
//! Only prehashed (`ED`) minisign signatures are accepted, the kind minisign and `tauri signer`
//! write by default.

use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use mochi_plugin_protocol::integration::{IntegrationManifest, INTEGRATION_PROTOCOL_VERSION};
use mochi_plugin_protocol::manifest::Manifest;
use mochi_plugin_protocol::PROTOCOL_VERSION;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The official key: the MochiPrep updater key (`plugins.updater.pubkey` in
/// `crates/mochi-launcher/tauri.conf.json` is base64 of this text). A test compares the two.
pub const OFFICIAL_KEY: &str = "untrusted comment: minisign public key: 10D591AE9B6E8A17\n\
                                RWQXim6brpHVEDyXF7AVoz1Vik67c2pLmTKWMhupC30qEcuViorfFPcU\n";

/// The only package format this build reads.
pub const PACKAGE_FORMAT: u64 = 1;

/// The target triple this build was compiled for; a package must name the same one.
pub const TARGET: &str = env!("TARGET");

/// The official exchanges' ids, which an integration can never take.
pub const RESERVED_IDS: &[&str] = &["okx", "bybit", "binance"];

/// What a plugin is for. Its manifest's `kind` says so; an exchange's has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginKind {
    Exchange,
    Integration,
}

/// A manifest a package can carry. The checks of a package and its installed files are the same
/// for every kind; only the manifest's shape and the protocol version it names differ.
pub trait PackagedManifest:
    DeserializeOwned + Clone + PartialEq + Eq + fmt::Debug + Send + Sync + 'static
{
    const KIND: PluginKind;
    /// The protocol version this build speaks with this kind.
    const PROTOCOL: u32;

    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn version(&self) -> &str;
    fn protocol_version(&self) -> u32;
    fn executable_sha256(&self) -> Option<&str>;
    fn target(&self) -> Option<&str>;
}

macro_rules! packaged_manifest {
    ($manifest:ty, $kind:ident, $protocol:expr) => {
        impl PackagedManifest for $manifest {
            const KIND: PluginKind = PluginKind::$kind;
            const PROTOCOL: u32 = $protocol;

            fn id(&self) -> &str {
                &self.id
            }
            fn name(&self) -> &str {
                &self.name
            }
            fn version(&self) -> &str {
                &self.version
            }
            fn protocol_version(&self) -> u32 {
                self.protocol_version
            }
            fn executable_sha256(&self) -> Option<&str> {
                self.executable_sha256.as_deref()
            }
            fn target(&self) -> Option<&str> {
                self.target.as_deref()
            }
        }
    };
}

packaged_manifest!(Manifest, Exchange, PROTOCOL_VERSION);
packaged_manifest!(
    IntegrationManifest,
    Integration,
    INTEGRATION_PROTOCOL_VERSION
);

/// Which key a package's signature must verify under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust<'a> {
    /// The official key: [`OFFICIAL_KEY`], or the [`crate::Installer`]'s own, which may be several.
    Official,
    /// A third-party publisher's minisign public key text, approved by the owner.
    Publisher(&'a str),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PackageError {
    #[error("The plugin package is not readable: {0}")]
    Malformed(String),
    #[error("The plugin package format {0} is not supported")]
    UnsupportedFormat(u64),
    #[error("The plugin manifest is not valid: {0}")]
    InvalidManifest(String),
    #[error("The publisher key is not a minisign public key")]
    InvalidKey,
    #[error("The plugin is signed by a different key than the one trusted")]
    WrongKey,
    #[error("The plugin's signature does not verify")]
    BadSignature,
    #[error("The plugin file does not match its signature")]
    ExecutableMismatch,
    #[error("The plugin is built for {found}, and this computer needs {expected}")]
    WrongTarget { found: String, expected: String },
    #[error("The plugin speaks protocol version {found}, and MochiPrep speaks version {expected}")]
    WrongProtocol { found: u32, expected: u32 },
    #[error("The plugin package is not the one that was verified")]
    NotVerified,
    #[error("The plugin files could not be read or written: {0}")]
    Files(String),
    #[error("The {0} plugin is not installed")]
    NotInstalled(String),
    /// A sound package of the other kind, handed to the wrong installer.
    #[error("{}", wrong_kind(*.0))]
    WrongKind(PluginKind),
}

fn wrong_kind(found: PluginKind) -> &'static str {
    match found {
        PluginKind::Exchange => "This is an exchange plugin. Install it in Settings > Exchanges.",
        PluginKind::Integration => {
            "This is an integration plugin. Install it in Settings > Integrations."
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackage {
    #[allow(dead_code)]
    format: u64,
    manifest: String,
    signature: String,
    publisher_key: String,
    executable: String,
}

/// A parsed package whose signature has not been checked yet: nothing in it is trusted.
#[derive(Clone)]
pub struct PackageOf<M> {
    manifest_text: String,
    manifest: M,
    signature: String,
    publisher_key: String,
    executable: Vec<u8>,
}

/// An exchange plugin's package.
pub type Package = PackageOf<Manifest>;
/// An integration plugin's package.
pub type IntegrationPackage = PackageOf<IntegrationManifest>;

impl<M: fmt::Debug> fmt::Debug for PackageOf<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Package")
            .field("manifest", &self.manifest)
            .field("publisher_key", &self.publisher_key)
            .field("executable_len", &self.executable.len())
            .finish_non_exhaustive()
    }
}

/// A package whose signature, executable hash, target and protocol all checked out. Its fields
/// are private, so it is only ever made by a verification and cannot be edited afterwards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedPackageOf<M> {
    manifest: M,
    key_id: String,
    official: bool,
    pub(crate) manifest_text: String,
    pub(crate) signature: String,
    /// The key text it verified under.
    pub(crate) trusted_key: String,
}

pub type VerifiedPackage = VerifiedPackageOf<Manifest>;
pub type VerifiedIntegration = VerifiedPackageOf<IntegrationManifest>;

impl<M> VerifiedPackageOf<M> {
    pub fn manifest(&self) -> &M {
        &self.manifest
    }

    /// The signing key's id, 16 upper-case hex digits as minisign prints it.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Verified under the official key.
    pub fn official(&self) -> bool {
        self.official
    }

    /// The key text it verified under.
    pub fn trusted_key(&self) -> &str {
        &self.trusted_key
    }
}

impl<M: PackagedManifest> PackageOf<M> {
    pub fn parse(bytes: &[u8]) -> Result<PackageOf<M>, PackageError> {
        let value: Value =
            serde_json::from_slice(bytes).map_err(|e| PackageError::Malformed(e.to_string()))?;
        // The format is read on its own first, so a newer package says so instead of failing on
        // a field this build does not know.
        let format = value
            .get("format")
            .and_then(Value::as_u64)
            .ok_or_else(|| PackageError::Malformed("no format number".into()))?;
        if format != PACKAGE_FORMAT {
            return Err(PackageError::UnsupportedFormat(format));
        }
        let raw: RawPackage =
            serde_json::from_value(value).map_err(|e| PackageError::Malformed(e.to_string()))?;
        let executable = STANDARD
            .decode(raw.executable.as_bytes())
            .map_err(|_| PackageError::Malformed("the executable is not base64".into()))?;
        let manifest = parse_manifest(raw.manifest.as_bytes())?;
        Ok(PackageOf {
            manifest_text: raw.manifest,
            manifest,
            signature: raw.signature,
            publisher_key: raw.publisher_key,
            executable,
        })
    }

    /// The manifest as the package states it, before any check.
    pub fn manifest(&self) -> &M {
        &self.manifest
    }

    /// The publisher key the package names, for the owner to approve.
    pub fn publisher_key(&self) -> &str {
        &self.publisher_key
    }

    /// The named publisher key's id, which the approval phrase quotes.
    pub fn key_id(&self) -> Result<String, PackageError> {
        key_id(&self.publisher_key)
    }

    /// Checks the package against `trust`, with `Official` meaning [`OFFICIAL_KEY`].
    pub fn verify(&self, trust: Trust<'_>) -> Result<VerifiedPackageOf<M>, PackageError> {
        self.verify_with(OFFICIAL_KEY, trust, TARGET)
    }

    /// [`PackageOf::verify`] as if this build were for `target`: the Node-signed test fixture is
    /// for one fixed target, and no other check is skipped.
    #[cfg(feature = "test-seams")]
    pub fn verify_for_target(
        &self,
        trust: Trust<'_>,
        target: &str,
    ) -> Result<VerifiedPackageOf<M>, PackageError> {
        self.verify_with(OFFICIAL_KEY, trust, target)
    }

    pub(crate) fn verify_with(
        &self,
        official_key: &str,
        trust: Trust<'_>,
        target: &str,
    ) -> Result<VerifiedPackageOf<M>, PackageError> {
        let trusted = match trust {
            Trust::Official => official_key,
            Trust::Publisher(key) => key,
        };
        let key_id = check_signature(self.manifest_text.as_bytes(), &self.signature, trusted)?;
        // The named key must be the trusted one, so what the owner approved is what signed.
        if key_line(&self.publisher_key)? != key_line(trusted)? {
            return Err(PackageError::WrongKey);
        }
        if sha256_hex(&self.executable) != expected_sha256(&self.manifest) {
            return Err(PackageError::ExecutableMismatch);
        }
        check_runs_here(&self.manifest, target)?;
        Ok(VerifiedPackageOf {
            manifest: self.manifest.clone(),
            key_id,
            official: trust == Trust::Official,
            manifest_text: self.manifest_text.clone(),
            signature: self.signature.clone(),
            trusted_key: trusted.to_string(),
        })
    }

    pub(crate) fn manifest_text(&self) -> &str {
        &self.manifest_text
    }

    pub(crate) fn signature(&self) -> &str {
        &self.signature
    }

    pub(crate) fn executable(&self) -> &[u8] {
        &self.executable
    }
}

/// Parses manifest bytes and checks what the files on disk depend on: an id and version that are
/// safe as folder names, and an executable hash and target to check. The kind is read on its own
/// first, so a plugin of the other kind says so instead of failing on a field it does not have.
pub(crate) fn parse_manifest<M: PackagedManifest>(bytes: &[u8]) -> Result<M, PackageError> {
    let invalid = |e: serde_json::Error| PackageError::InvalidManifest(e.to_string());
    let value: Value = serde_json::from_slice(bytes).map_err(invalid)?;
    let kind = match value.get("kind") {
        None => PluginKind::Exchange,
        Some(Value::String(kind)) if kind == "integration" => PluginKind::Integration,
        Some(_) => {
            return Err(PackageError::InvalidManifest(
                "this MochiPrep does not know its kind of plugin".into(),
            ))
        }
    };
    if kind != M::KIND {
        return Err(PackageError::WrongKind(kind));
    }
    let manifest: M = serde_json::from_slice(bytes).map_err(invalid)?;
    if kind == PluginKind::Integration && RESERVED_IDS.contains(&manifest.id()) {
        return Err(PackageError::InvalidManifest(
            "its id belongs to an exchange".into(),
        ));
    }
    if !safe_id(manifest.id()) {
        return Err(PackageError::InvalidManifest(
            "the id must be lowercase letters, digits, - or _, end in a letter or digit, and not be a device name".into(),
        ));
    }
    if !safe_version(manifest.version()) {
        return Err(PackageError::InvalidManifest(
            "the version must be letters, digits, ., - or +, end in a letter or digit, and not be a device name".into(),
        ));
    }
    let sha_ok = manifest.executable_sha256().is_some_and(|sha| {
        sha.len() == 64 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    });
    if !sha_ok {
        return Err(PackageError::InvalidManifest(
            "executable_sha256 must be 64 lowercase hex digits".into(),
        ));
    }
    if manifest.target().is_none_or(str::is_empty) {
        return Err(PackageError::InvalidManifest("there is no target".into()));
    }
    Ok(manifest)
}

/// A plugin id, which is also its folder name: lowercase letters, digits, `-` and `_`, starting
/// with a letter and ending with a letter or digit.
pub fn safe_id(id: &str) -> bool {
    id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id.ends_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && !reserved_on_windows(id)
}

/// A version, which is also a folder name: it starts and ends with a letter or digit, so it is
/// never `.`, `..`, hidden, or a name Windows silently strips a trailing dot from (which would
/// make the cleanup after an install delete the folder just written).
pub(crate) fn safe_version(version: &str) -> bool {
    version.len() <= 64
        && version.starts_with(|c: char| c.is_ascii_alphanumeric())
        && version.ends_with(|c: char| c.is_ascii_alphanumeric())
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        && !reserved_on_windows(version)
}

/// Windows device names, which name a device instead of a folder even with an extension
/// (`con.1`). Refused on every platform, so a package installs the same everywhere.
fn reserved_on_windows(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    match stem.as_str() {
        "con" | "prn" | "aux" | "nul" => true,
        _ => {
            stem.len() == 4
                && (stem.starts_with("com") || stem.starts_with("lpt"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9')
        }
    }
}

/// The id of the key that made `signature_text`, once it verifies over `message` under
/// `trusted_key`.
pub(crate) fn check_signature(
    message: &[u8],
    signature_text: &str,
    trusted_key: &str,
) -> Result<String, PackageError> {
    let key =
        minisign_verify::PublicKey::decode(trusted_key).map_err(|_| PackageError::InvalidKey)?;
    let signature = minisign_verify::Signature::decode(signature_text)
        .map_err(|_| PackageError::BadSignature)?;
    // allow_legacy = false: only the prehashed kind.
    key.verify(message, &signature, false)
        .map_err(|e| match e {
            minisign_verify::Error::UnexpectedKeyId => PackageError::WrongKey,
            _ => PackageError::BadSignature,
        })?;
    key_id(trusted_key)
}

/// The manifest's target and protocol fit this build.
pub(crate) fn check_runs_here<M: PackagedManifest>(
    manifest: &M,
    target: &str,
) -> Result<(), PackageError> {
    let found = manifest.target().unwrap_or_default();
    if found != target {
        return Err(PackageError::WrongTarget {
            found: found.to_string(),
            expected: target.to_string(),
        });
    }
    if manifest.protocol_version() != M::PROTOCOL {
        return Err(PackageError::WrongProtocol {
            found: manifest.protocol_version(),
            expected: M::PROTOCOL,
        });
    }
    Ok(())
}

pub(crate) fn expected_sha256<M: PackagedManifest>(manifest: &M) -> &str {
    manifest.executable_sha256().unwrap_or_default()
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The decoded key line of a minisign public key text: algorithm, key id and key, 42 bytes.
fn key_line(key_text: &str) -> Result<Vec<u8>, PackageError> {
    let line = key_text.lines().nth(1).ok_or(PackageError::InvalidKey)?;
    let bin = STANDARD
        .decode(line.trim().as_bytes())
        .map_err(|_| PackageError::InvalidKey)?;
    if bin.len() != 42 {
        return Err(PackageError::InvalidKey);
    }
    Ok(bin)
}

/// A minisign key's id as minisign prints it: the 8 id bytes read as a little-endian number, in
/// 16 upper-case hex digits.
pub fn key_id(key_text: &str) -> Result<String, PackageError> {
    let bin = key_line(key_text)?;
    let id: [u8; 8] = bin[2..10].try_into().expect("8 bytes");
    Ok(format!("{:016X}", u64::from_le_bytes(id)))
}

/// Whether two minisign public key texts hold the same key. Only the key line counts: the
/// comment above it is free text anyone can change. A text that is not a key matches nothing.
pub fn same_key(a: &str, b: &str) -> bool {
    matches!((key_line(a), key_line(b)), (Ok(a), Ok(b)) if a == b)
}
