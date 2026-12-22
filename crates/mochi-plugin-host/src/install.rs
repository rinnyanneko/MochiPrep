//! Installed plugins: `plugins/<id>/<version>/` holds the executable (`plugin.exe` on Windows,
//! `plugin` elsewhere), `manifest.json` (the signed bytes), `manifest.json.minisig` and
//! `publisher.pub` (the key it verified under). Nothing on disk is trusted: every start re-reads
//! the files and checks the signature and the executable's hash again.

use std::fs;
use std::io::{self, Read};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use mochi_plugin_protocol::integration::IntegrationManifest;
use mochi_plugin_protocol::manifest::Manifest;
use sha2::{Digest, Sha256};

use crate::package::{
    check_runs_here, check_signature, expected_sha256, hex, key_id, parse_manifest, safe_id,
    safe_version, same_key, sha256_hex, PackageError, PackageOf, PackagedManifest, Trust,
    VerifiedPackageOf, OFFICIAL_KEY, TARGET,
};

const EXECUTABLE: &str = if cfg!(windows) {
    "plugin.exe"
} else {
    "plugin"
};
const MANIFEST: &str = "manifest.json";
const SIGNATURE: &str = "manifest.json.minisig";
const PUBLISHER_KEY: &str = "publisher.pub";
/// A version folder being written; `installed` skips folders starting with a dot.
const STAGING_PREFIX: &str = ".installing-";
/// An id's earlier files while a change is not recorded yet; no id starts with a dot.
const ASIDE_PREFIX: &str = ".replaced-";

/// One installed plugin as its files describe it, not yet verified for a start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPluginOf<M> {
    pub id: String,
    pub version: String,
    /// `plugins/<id>/<version>`.
    pub dir: PathBuf,
    pub manifest: M,
    /// The key it verified under at install, as `publisher.pub` holds it.
    pub publisher_key: String,
    pub key_id: String,
}

pub type InstalledPlugin = InstalledPluginOf<Manifest>;
pub type InstalledIntegration = InstalledPluginOf<IntegrationManifest>;

/// Installs plugins of one kind. Both kinds share the plugins folder, with one namespace of ids;
/// an installer sees only its own kind's.
pub struct InstallerOf<M> {
    dir: PathBuf,
    /// The keys this build takes as official, never empty. A Dev build has two.
    official_keys: Vec<String>,
    kind: PhantomData<fn() -> M>,
}

pub type Installer = InstallerOf<Manifest>;
pub type IntegrationInstaller = InstallerOf<IntegrationManifest>;

/// [`Trust`] that owns its key, so a plugin source can keep it for every restart. It comes from
/// the owner's record of the plugin, never from `publisher.pub` on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstalledTrust {
    Official,
    /// The approved publisher's minisign public key text.
    Publisher(String),
}

impl InstalledTrust {
    pub fn as_trust(&self) -> Trust<'_> {
        match self {
            InstalledTrust::Official => Trust::Official,
            InstalledTrust::Publisher(key) => Trust::Publisher(key),
        }
    }
}

/// A plugin's earlier files while it is replaced or removed, so a change that fails can be
/// undone. Dropped without [`SetAside::finish`], they stay for [`InstallerOf::left_aside`].
#[must_use]
#[derive(Debug)]
pub struct SetAside {
    /// `plugins/<id>`.
    current: PathBuf,
    aside: PathBuf,
}

impl SetAside {
    /// Deletes the earlier files when the change was `kept`, or puts them back in place of
    /// whatever it left. What fails is logged: a plugin's files are checked before every start.
    pub fn finish(self, kept: bool) {
        let done = if kept {
            remove_dir(&self.aside)
        } else {
            remove_dir(&self.current).and_then(|()| move_dir(&self.aside, &self.current))
        };
        if let Err(error) = done {
            tracing::warn!(%error, kept, "could not clean up after changing a plugin");
        }
    }
}

impl<M: PackagedManifest> InstallerOf<M> {
    /// Plugins under `plugins_dir`, with [`OFFICIAL_KEY`] as the official key.
    pub fn new(plugins_dir: impl Into<PathBuf>) -> InstallerOf<M> {
        InstallerOf {
            kind: PhantomData,
            dir: plugins_dir.into(),
            official_keys: vec![OFFICIAL_KEY.to_string()],
        }
    }

    /// An installer whose official key is `key_text`, so tests can sign official packages.
    #[cfg(feature = "test-seams")]
    pub fn with_official_key(
        plugins_dir: impl Into<PathBuf>,
        key_text: impl Into<String>,
    ) -> InstallerOf<M> {
        InstallerOf {
            kind: PhantomData,
            dir: plugins_dir.into(),
            official_keys: vec![key_text.into()],
        }
    }

    /// This installer, also taking `key_text` as an official key: how a Dev build accepts the
    /// plugins of its own channel beside the released ones.
    #[must_use]
    pub fn also_official(mut self, key_text: impl Into<String>) -> InstallerOf<M> {
        self.official_keys.push(key_text.into());
        self
    }

    /// Whether `key_text` is one of this installer's official keys.
    pub fn is_official_key(&self, key_text: &str) -> bool {
        self.official_keys.iter().any(|key| same_key(key_text, key))
    }

    /// Checks a minisign `signature_text` over `message` under this installer's official keys:
    /// how the official plugin catalog is checked before anything in it is read.
    pub fn check_official_signature(
        &self,
        message: &[u8],
        signature_text: &str,
    ) -> Result<(), PackageError> {
        let mut refused = PackageError::WrongKey;
        for key in &self.official_keys {
            match check_signature(message, signature_text, key) {
                Ok(_) => return Ok(()),
                // Another key says nothing about the signature; a failure under its own does.
                Err(PackageError::WrongKey) => {}
                Err(error) => refused = error,
            }
        }
        Err(refused)
    }

    /// [`PackageOf::verify`], with `Official` meaning this installer's official keys.
    pub fn verify(
        &self,
        package: &PackageOf<M>,
        trust: Trust<'_>,
    ) -> Result<VerifiedPackageOf<M>, PackageError> {
        // The official key the package names. One that names none of them fails under the first.
        let official = self
            .official_keys
            .iter()
            .find(|key| same_key(key, package.publisher_key()))
            .unwrap_or(&self.official_keys[0]);
        package.verify_with(official, trust, TARGET)
    }

    /// Writes the package's files and removes every other version of the same id. `bytes` must be
    /// the package `verified` came from. A running plugin keeps its executable open on Windows,
    /// so stop it first: a folder that cannot be removed fails the install.
    pub fn install(
        &self,
        verified: &VerifiedPackageOf<M>,
        bytes: &[u8],
    ) -> Result<InstalledPluginOf<M>, PackageError> {
        let package = PackageOf::<M>::parse(bytes)?;
        if package.manifest_text() != verified.manifest_text
            || package.signature() != verified.signature
        {
            return Err(PackageError::NotVerified);
        }
        // From here on everything comes from the re-parsed package, whose signed text equals the
        // verified one. The signed manifest names the hash, so another executable fails.
        let manifest = package.manifest();
        if sha256_hex(package.executable()) != expected_sha256(manifest) {
            return Err(PackageError::ExecutableMismatch);
        }
        let id = manifest.id();
        let version = manifest.version();
        let id_dir = self.dir.join(id);
        let staging = id_dir.join(format!("{STAGING_PREFIX}{version}"));
        let final_dir = id_dir.join(version);

        remove_dir(&staging)?;
        fs::create_dir_all(&staging).map_err(files("create", &staging))?;
        write(&staging.join(EXECUTABLE), package.executable())?;
        make_executable(&staging.join(EXECUTABLE))?;
        write(&staging.join(MANIFEST), package.manifest_text().as_bytes())?;
        write(&staging.join(SIGNATURE), package.signature().as_bytes())?;
        write(
            &staging.join(PUBLISHER_KEY),
            verified.trusted_key.as_bytes(),
        )?;
        remove_dir(&final_dir)?;
        fs::rename(&staging, &final_dir).map_err(files("move", &final_dir))?;

        for entry in fs::read_dir(&id_dir).map_err(files("list", &id_dir))? {
            let entry = entry.map_err(files("list", &id_dir))?;
            if entry.file_name() != version {
                let path = entry.path();
                if path.is_dir() {
                    remove_dir(&path)?;
                } else {
                    fs::remove_file(&path).map_err(files("remove", &path))?;
                }
            }
        }
        Ok(InstalledPluginOf {
            id: id.to_string(),
            version: version.to_string(),
            dir: final_dir,
            manifest: manifest.clone(),
            publisher_key: verified.trusted_key.clone(),
            key_id: verified.key_id().to_string(),
        })
    }

    /// [`Self::install`], keeping what was installed under that id until the caller recorded the
    /// change. When this fails the earlier files are back in place.
    pub fn replace(
        &self,
        verified: &VerifiedPackageOf<M>,
        bytes: &[u8],
    ) -> Result<(InstalledPluginOf<M>, SetAside), PackageError> {
        let earlier = self.set_aside(verified.manifest().id())?;
        match self.install(verified, bytes) {
            Ok(installed) => Ok((installed, earlier)),
            Err(error) => {
                earlier.finish(false);
                Err(error)
            }
        }
    }

    /// Takes every installed version of `id` out of use, without deleting it yet. One that is
    /// not installed is not an error. Files left aside by a change that was recorded must be
    /// gone before this.
    pub fn set_aside(&self, id: &str) -> Result<SetAside, PackageError> {
        // The id comes from a caller, so it must not name anything outside the plugins folder.
        if !safe_id(id) {
            return Err(not_a_plugin(id));
        }
        let files = self.aside(id);
        // Files still there are those an earlier change could not put back: they stay the ones
        // to go back to, and what that change left in their place goes.
        if files.aside.is_dir() {
            remove_dir(&files.current)?;
        } else {
            move_dir(&files.current, &files.aside)?;
        }
        Ok(files)
    }

    /// The files of `id` a change set aside and never finished with.
    pub fn left_aside(&self, id: &str) -> Option<SetAside> {
        let files = self.aside(id);
        (safe_id(id) && files.aside.is_dir()).then_some(files)
    }

    fn aside(&self, id: &str) -> SetAside {
        SetAside {
            current: self.dir.join(id),
            aside: self.dir.join(format!("{ASIDE_PREFIX}{id}")),
        }
    }

    /// Every installed plugin whose files are readable, by id and version. An unreadable folder
    /// is logged and left out; it could never pass `verify_before_start` anyway.
    pub fn installed(&self) -> Vec<InstalledPluginOf<M>> {
        let mut out = Vec::new();
        for id_dir in subdirs(&self.dir) {
            for version_dir in subdirs(&id_dir) {
                match load(&id_dir, &version_dir) {
                    Ok(Some(plugin)) => out.push(plugin),
                    Ok(None) => {}
                    // The other kind's installer lists it.
                    Err(PackageError::WrongKind(_)) => {}
                    Err(error) => tracing::warn!(
                        dir = %version_dir.display(),
                        %error,
                        "skipping an unreadable installed plugin"
                    ),
                }
            }
        }
        out.sort_by(|a, b| (&a.id, &a.version).cmp(&(&b.id, &b.version)));
        out
    }

    /// Whether `version` of `id` is installed and says it is signed by `key_text`. Nothing is
    /// verified: this tells which plugin the files are, not whether they may run.
    pub fn holds(&self, id: &str, version: &str, key_text: &str) -> bool {
        self.installed().iter().any(|plugin| {
            plugin.id == id
                && plugin.version == version
                && same_key(&plugin.publisher_key, key_text)
        })
    }

    /// Re-reads the plugin's files and checks them again: the signature over `manifest.json`
    /// under `trust`, that the manifest is the one for this folder, the target and protocol, and
    /// the executable's hash. Returns the executable to start.
    pub fn verify_before_start(
        &self,
        plugin: &InstalledPluginOf<M>,
        trust: Trust<'_>,
    ) -> Result<PathBuf, PackageError> {
        self.verify_for_start(plugin, trust).map(|(exe, _)| exe)
    }

    /// [`Self::verify_before_start`], also returning the manifest it verified.
    pub fn verify_for_start(
        &self,
        plugin: &InstalledPluginOf<M>,
        trust: Trust<'_>,
    ) -> Result<(PathBuf, M), PackageError> {
        let manifest = self.verified_manifest(plugin, trust)?;
        let exe = self
            .dir
            .join(&plugin.id)
            .join(&plugin.version)
            .join(EXECUTABLE);
        if hash_file(&exe)? != expected_sha256(&manifest) {
            return Err(PackageError::ExecutableMismatch);
        }
        Ok((exe, manifest))
    }

    /// The plugin's manifest, read again from its files and checked as for a start, except for
    /// the executable's hash: cheap enough to read while the server starts.
    pub fn verified_manifest(
        &self,
        plugin: &InstalledPluginOf<M>,
        trust: Trust<'_>,
    ) -> Result<M, PackageError> {
        if !safe_id(&plugin.id) || !safe_version(&plugin.version) {
            return Err(not_a_plugin(&plugin.id));
        }
        let dir = self.dir.join(&plugin.id).join(&plugin.version);
        let manifest_bytes = read(&dir.join(MANIFEST))?;
        let signature = String::from_utf8(read(&dir.join(SIGNATURE))?)
            .map_err(|_| PackageError::BadSignature)?;
        match trust {
            Trust::Official => self.check_official_signature(&manifest_bytes, &signature)?,
            Trust::Publisher(key) => {
                check_signature(&manifest_bytes, &signature, key)?;
            }
        }
        let manifest: M = parse_manifest(&manifest_bytes)?;
        if manifest.id() != plugin.id || manifest.version() != plugin.version {
            return Err(PackageError::InvalidManifest(
                "it names another plugin than its folder".into(),
            ));
        }
        check_runs_here(&manifest, TARGET)?;
        Ok(manifest)
    }

    /// The installed plugin `id` at `version`, its executable and the manifest
    /// [`Self::verify_for_start`] checked under `trust`.
    pub fn executable_for_start(
        &self,
        id: &str,
        version: &str,
        trust: Trust<'_>,
    ) -> Result<(PathBuf, M), PackageError> {
        let plugin = self
            .installed()
            .into_iter()
            .find(|plugin| plugin.id == id && plugin.version == version)
            .ok_or_else(|| PackageError::NotInstalled(id.to_string()))?;
        self.verify_for_start(&plugin, trust)
    }

    /// Removes every installed version of `id`. Removing one that is not installed is not an
    /// error.
    pub fn remove(&self, id: &str) -> Result<(), PackageError> {
        // The id comes from a caller, so it must not name anything outside the plugins folder.
        if !safe_id(id) {
            return Err(not_a_plugin(id));
        }
        remove_dir(&self.dir.join(id))
    }
}

/// The plugin in `version_dir`, or `None` for a folder being written or set aside.
fn load<M: PackagedManifest>(
    id_dir: &Path,
    version_dir: &Path,
) -> Result<Option<InstalledPluginOf<M>>, PackageError> {
    let (Some(id), Some(version)) = (file_name(id_dir), file_name(version_dir)) else {
        return Ok(None);
    };
    if version.starts_with('.') || id.starts_with('.') {
        return Ok(None);
    }
    let manifest: M = parse_manifest(&read(&version_dir.join(MANIFEST))?)?;
    if manifest.id() != id || manifest.version() != version {
        return Err(PackageError::InvalidManifest(
            "it names another plugin than its folder".into(),
        ));
    }
    let publisher_key = String::from_utf8(read(&version_dir.join(PUBLISHER_KEY))?)
        .map_err(|_| PackageError::InvalidKey)?;
    Ok(Some(InstalledPluginOf {
        key_id: key_id(&publisher_key)?,
        id,
        version,
        dir: version_dir.to_path_buf(),
        manifest,
        publisher_key,
    }))
}

fn not_a_plugin(id: &str) -> PackageError {
    PackageError::InvalidManifest(format!("{id:?} is not a plugin id"))
}

fn file_name(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_string)
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect()
}

/// Streams the file through sha256, so a large executable is never held in memory at once.
fn hash_file(path: &Path) -> Result<String, PackageError> {
    let mut file = fs::File::open(path).map_err(files("read", path))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(files("read", path))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn files<'a>(action: &'static str, path: &'a Path) -> impl FnOnce(io::Error) -> PackageError + 'a {
    move |e| PackageError::Files(format!("{action} {}: {e}", path.display()))
}

fn read(path: &Path) -> Result<Vec<u8>, PackageError> {
    fs::read(path).map_err(files("read", path))
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), PackageError> {
    fs::write(path, bytes).map_err(files("write", path))
}

fn remove_dir(path: &Path) -> Result<(), PackageError> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(files("remove", path)(e)),
        _ => Ok(()),
    }
}

/// Moves `from`, if it is there.
fn move_dir(from: &Path, to: &Path) -> Result<(), PackageError> {
    match fs::rename(from, to) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(files("move", from)(e)),
        _ => Ok(()),
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), PackageError> {
    use std::os::unix::fs::PermissionsExt;
    // Owner only: the server runs plugins as the same user, and nobody else needs to read or run
    // a program that will be handed exchange keys.
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(files("chmod", path))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), PackageError> {
    Ok(())
}
