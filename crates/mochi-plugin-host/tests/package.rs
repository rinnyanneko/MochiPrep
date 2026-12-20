//! Signed plugin packages: what verifies, what is refused, and what installing leaves on disk.
//!
//! `fixtures/signed-by-node.mochiplugin` and `fixtures/node-key.pub` were written once by the Node
//! signer, with a throwaway key whose secret was never saved:
//!
//! ```js
//! // node --input-type=module, from the repository root
//! import { readFileSync, writeFileSync } from 'node:fs';
//! import { generateKey, publicKeyText } from './scripts/minisign.mjs';
//! import { buildPackage } from './scripts/plugin-package.mjs';
//! const key = generateKey();
//! writeFileSync('crates/mochi-plugin-host/tests/fixtures/node-key.pub', publicKeyText(key.publicKey, key.keyId));
//! writeFileSync('crates/mochi-plugin-host/tests/fixtures/signed-by-node.mochiplugin', buildPackage({
//!   exe: Buffer.from('MZ-fake-plugin'),
//!   staticManifest: readFileSync('crates/mochi-exchange-okx/manifest.json', 'utf8'),
//!   target: 'x86_64-pc-windows-msvc',
//!   secret: key,
//! }));
//! ```
//!
//! It is the check that the Node signer and the Rust verifier agree. Its target is fixed, so the
//! test checks it with `Package::verify_for_target` (test-seams) instead of this build's target.

use mochi_plugin_host::package::{Package, PackageError, Trust, OFFICIAL_KEY, TARGET};
use mochi_plugin_host::test_signer::{package_bytes, TestKey};
use mochi_plugin_host::Installer;
use serde_json::Value;

const NODE_FIXTURE_TARGET: &str = "x86_64-pc-windows-msvc";

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn okx_manifest() -> String {
    std::fs::read_to_string(format!(
        "{}/../mochi-exchange-okx/manifest.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// The OKX manifest with another version.
fn okx_manifest_version(version: &str) -> String {
    let mut manifest: Value = serde_json::from_str(&okx_manifest()).unwrap();
    manifest["version"] = Value::from(version);
    serde_json::to_string_pretty(&manifest).unwrap()
}

const EXE: &[u8] = b"\x7fELF-or-MZ, a few bytes standing in for the plugin";

#[test]
fn node_signed_fixture_verifies() {
    let bytes = std::fs::read(fixture("signed-by-node.mochiplugin")).unwrap();
    let key = std::fs::read_to_string(fixture("node-key.pub")).unwrap();
    let package = Package::parse(&bytes).unwrap();
    assert_eq!(package.publisher_key(), key);
    let verified = package
        .verify_for_target(Trust::Publisher(&key), NODE_FIXTURE_TARGET)
        .unwrap();
    assert_eq!(verified.manifest().id, "okx");
    assert!(!verified.official());
    let comment_id = key.lines().next().unwrap().rsplit(' ').next().unwrap();
    assert_eq!(verified.key_id(), comment_id);
    assert_eq!(verified.key_id().len(), 16);
    assert_eq!(package.key_id().unwrap(), verified.key_id());
}

#[test]
fn official_key_matches_updater_key() {
    use base64::Engine;
    let conf: Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/../mochi-launcher/tauri.conf.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    let pubkey = conf["plugins"]["updater"]["pubkey"].as_str().unwrap();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(pubkey)
        .unwrap();
    assert_eq!(String::from_utf8(decoded).unwrap(), OFFICIAL_KEY);
}

#[test]
fn tampered_manifest_refused() {
    let key = TestKey::generate();
    let bytes = package_bytes(&key, &okx_manifest(), EXE, TARGET);
    let mut package: Value = serde_json::from_slice(&bytes).unwrap();
    let manifest = package["manifest"]
        .as_str()
        .unwrap()
        .replace("www.okx.com", "www.okx.evil");
    package["manifest"] = Value::from(manifest);
    let tampered = Package::parse(&serde_json::to_vec(&package).unwrap()).unwrap();
    let error = tampered
        .verify(Trust::Publisher(&key.public_key_text()))
        .unwrap_err();
    assert_eq!(error, PackageError::BadSignature);
}

#[test]
fn tampered_executable_in_the_package_refused() {
    let key = TestKey::generate();
    let bytes = package_bytes(&key, &okx_manifest(), EXE, TARGET);
    let mut package: Value = serde_json::from_slice(&bytes).unwrap();
    package["executable"] = Value::from("AAAA");
    let tampered = Package::parse(&serde_json::to_vec(&package).unwrap()).unwrap();
    let error = tampered
        .verify(Trust::Publisher(&key.public_key_text()))
        .unwrap_err();
    assert_eq!(error, PackageError::ExecutableMismatch);
}

#[test]
fn tampered_executable_refused_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let trusted = key.public_key_text();
    let installer = Installer::new(dir.path());
    let bytes = package_bytes(&key, &okx_manifest(), EXE, TARGET);
    let verified = installer
        .verify(&Package::parse(&bytes).unwrap(), Trust::Publisher(&trusted))
        .unwrap();
    let installed = installer.install(&verified, &bytes).unwrap();
    let exe = installer
        .verify_before_start(&installed, Trust::Publisher(&trusted))
        .unwrap();
    assert_eq!(std::fs::read(&exe).unwrap(), EXE);

    let mut flipped = std::fs::read(&exe).unwrap();
    flipped[3] ^= 1;
    std::fs::write(&exe, flipped).unwrap();
    let error = installer
        .verify_before_start(&installed, Trust::Publisher(&trusted))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "The plugin file does not match its signature"
    );
}

#[test]
fn tampered_manifest_refused_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let trusted = key.public_key_text();
    let installer = Installer::new(dir.path());
    let bytes = package_bytes(&key, &okx_manifest(), EXE, TARGET);
    let verified = installer
        .verify(&Package::parse(&bytes).unwrap(), Trust::Publisher(&trusted))
        .unwrap();
    let installed = installer.install(&verified, &bytes).unwrap();
    let manifest = installed.dir.join("manifest.json");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("www.okx.com", "www.okx.evil")).unwrap();
    let error = installer
        .verify_before_start(&installed, Trust::Publisher(&trusted))
        .unwrap_err();
    assert_eq!(error, PackageError::BadSignature);
}

#[test]
fn wrong_target_refused() {
    let key = TestKey::generate();
    let bytes = package_bytes(&key, &okx_manifest(), EXE, "riscv64gc-unknown-none-elf");
    let error = Package::parse(&bytes)
        .unwrap()
        .verify(Trust::Publisher(&key.public_key_text()))
        .unwrap_err();
    assert_eq!(
        error,
        PackageError::WrongTarget {
            found: "riscv64gc-unknown-none-elf".into(),
            expected: TARGET.into(),
        }
    );
}

#[test]
fn wrong_protocol_refused() {
    let key = TestKey::generate();
    let mut manifest: Value = serde_json::from_str(&okx_manifest()).unwrap();
    manifest["protocol_version"] = Value::from(2);
    let bytes = package_bytes(&key, &manifest.to_string(), EXE, TARGET);
    let error = Package::parse(&bytes)
        .unwrap()
        .verify(Trust::Publisher(&key.public_key_text()))
        .unwrap_err();
    assert_eq!(
        error,
        PackageError::WrongProtocol {
            found: 2,
            expected: 1
        }
    );
}

#[test]
fn wrong_key_refused() {
    let signer = TestKey::generate();
    let other = TestKey::generate();
    let package = Package::parse(&package_bytes(&signer, &okx_manifest(), EXE, TARGET)).unwrap();
    assert_eq!(
        package
            .verify(Trust::Publisher(&other.public_key_text()))
            .unwrap_err(),
        PackageError::WrongKey
    );
    // A third-party package is not official.
    assert_eq!(
        package.verify(Trust::Official).unwrap_err(),
        PackageError::WrongKey
    );
}

#[test]
fn official_trust_uses_the_installer_key() {
    let dir = tempfile::tempdir().unwrap();
    let official = TestKey::generate();
    let installer = Installer::with_official_key(dir.path(), official.public_key_text());
    let package = Package::parse(&package_bytes(&official, &okx_manifest(), EXE, TARGET)).unwrap();
    let verified = installer.verify(&package, Trust::Official).unwrap();
    assert!(verified.official());
    assert_eq!(verified.key_id(), official.key_id());
    // The real official key did not sign it.
    assert_eq!(
        package.verify(Trust::Official).unwrap_err(),
        PackageError::WrongKey
    );
}

/// A Dev build takes its channel's key beside the release key; any other build only the latter.
#[test]
fn a_second_official_key_counts_only_where_it_was_added() {
    let dir = tempfile::tempdir().unwrap();
    let (release, dev, other) = (
        TestKey::generate(),
        TestKey::generate(),
        TestKey::generate(),
    );
    let stable = Installer::with_official_key(dir.path(), release.public_key_text());
    let both = Installer::with_official_key(dir.path(), release.public_key_text())
        .also_official(dev.public_key_text());
    let packed = |key: &TestKey| package_bytes(key, &okx_manifest(), EXE, TARGET);
    let check = |installer: &Installer, key: &TestKey| {
        let package = Package::parse(&packed(key)).unwrap();
        installer
            .verify(&package, Trust::Official)
            .map(|v| v.key_id().to_string())
    };

    assert_eq!(check(&both, &release).unwrap(), release.key_id());
    assert_eq!(check(&both, &dev).unwrap(), dev.key_id());
    assert_eq!(check(&both, &other).unwrap_err(), PackageError::WrongKey);
    assert_eq!(check(&stable, &dev).unwrap_err(), PackageError::WrongKey);
    assert!(both.is_official_key(&dev.public_key_text()));
    assert!(!stable.is_official_key(&dev.public_key_text()));

    // A catalog follows the same keys, and a changed one is refused under either.
    let signed = dev.sign(b"catalog");
    assert!(both.check_official_signature(b"catalog", &signed).is_ok());
    assert_eq!(
        both.check_official_signature(b"changed", &signed)
            .unwrap_err(),
        PackageError::BadSignature
    );
    assert_eq!(
        stable
            .check_official_signature(b"catalog", &signed)
            .unwrap_err(),
        PackageError::WrongKey
    );

    // So do the installed files, before every start.
    let bytes = packed(&dev);
    let verified = both
        .verify(&Package::parse(&bytes).unwrap(), Trust::Official)
        .unwrap();
    let installed = both.install(&verified, &bytes).unwrap();
    assert!(both
        .verify_before_start(&installed, Trust::Official)
        .is_ok());
    assert_eq!(
        stable
            .verify_before_start(&installed, Trust::Official)
            .unwrap_err(),
        PackageError::WrongKey
    );
}

#[test]
fn install_replaces_older_version() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let trusted = key.public_key_text();
    let installer = Installer::new(dir.path());
    let install = |version: &str| {
        let bytes = package_bytes(&key, &okx_manifest_version(version), EXE, TARGET);
        let verified = installer
            .verify(&Package::parse(&bytes).unwrap(), Trust::Publisher(&trusted))
            .unwrap();
        installer.install(&verified, &bytes).unwrap()
    };
    let old = install("0.1.0");
    assert!(old.dir.ends_with("okx/0.1.0"));
    let new = install("0.1.1");

    assert!(!old.dir.exists());
    let exe_name = if cfg!(windows) {
        "plugin.exe"
    } else {
        "plugin"
    };
    for file in [
        exe_name,
        "manifest.json",
        "manifest.json.minisig",
        "publisher.pub",
    ] {
        assert!(new.dir.join(file).is_file(), "{file}");
    }
    assert_eq!(
        std::fs::read_to_string(new.dir.join("publisher.pub")).unwrap(),
        trusted
    );
    let entries: Vec<_> = std::fs::read_dir(dir.path().join("okx"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["0.1.1"]);

    let installed = installer.installed();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].id, "okx");
    assert_eq!(installed[0].version, "0.1.1");
    assert_eq!(installed[0].key_id, key.key_id());
    installer
        .verify_before_start(&installed[0], Trust::Publisher(&trusted))
        .unwrap();

    installer.remove("okx").unwrap();
    assert!(installer.installed().is_empty());
}

#[cfg(unix)]
#[test]
fn installed_executable_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let trusted = key.public_key_text();
    let installer = Installer::new(dir.path());
    let bytes = package_bytes(&key, &okx_manifest(), EXE, TARGET);
    let verified = installer
        .verify(&Package::parse(&bytes).unwrap(), Trust::Publisher(&trusted))
        .unwrap();
    let installed = installer.install(&verified, &bytes).unwrap();
    let mode = std::fs::metadata(installed.dir.join("plugin"))
        .unwrap()
        .permissions()
        .mode();
    // Runnable by its owner, and nobody else may read or run a program handed exchange keys.
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn install_refuses_bytes_other_than_the_verified_package() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let trusted = key.public_key_text();
    let installer = Installer::new(dir.path());
    let first = package_bytes(&key, &okx_manifest_version("0.1.0"), EXE, TARGET);
    let second = package_bytes(&key, &okx_manifest_version("0.2.0"), EXE, TARGET);
    let verified = installer
        .verify(&Package::parse(&first).unwrap(), Trust::Publisher(&trusted))
        .unwrap();
    assert_eq!(
        installer.install(&verified, &second).unwrap_err(),
        PackageError::NotVerified
    );
    assert!(installer.installed().is_empty());
}

#[test]
fn unsafe_ids_and_versions_are_refused() {
    let key = TestKey::generate();
    for (field, value) in [
        ("id", "../okx"),
        ("id", "OKX"),
        ("version", ".."),
        ("version", "1/2"),
        // Windows strips a trailing dot from a folder name.
        ("version", "1.0."),
        ("id", "okx."),
        ("id", "okx-"),
        // Windows device names, also with an extension.
        ("id", "con"),
        ("id", "lpt9"),
        ("version", "CON.1"),
        ("version", "com1"),
        ("version", "Nul.0.1"),
    ] {
        let mut manifest: Value = serde_json::from_str(&okx_manifest()).unwrap();
        manifest[field] = Value::from(value);
        let bytes = package_bytes(&key, &manifest.to_string(), EXE, TARGET);
        assert!(
            matches!(
                Package::parse(&bytes),
                Err(PackageError::InvalidManifest(_))
            ),
            "{field} {value}"
        );
    }
}

#[test]
fn names_close_to_reserved_ones_are_accepted() {
    let key = TestKey::generate();
    for (field, value) in [
        ("id", "console"),
        ("id", "com10"),
        ("id", "lpt0"),
        ("version", "1.0.0+build.1"),
        ("version", "auxiliary"),
    ] {
        let mut manifest: Value = serde_json::from_str(&okx_manifest()).unwrap();
        manifest[field] = Value::from(value);
        let bytes = package_bytes(&key, &manifest.to_string(), EXE, TARGET);
        Package::parse(&bytes).unwrap_or_else(|e| panic!("{field} {value}: {e}"));
    }
}

#[test]
fn unknown_format_refused() {
    let key = TestKey::generate();
    let mut package: Value =
        serde_json::from_slice(&package_bytes(&key, &okx_manifest(), EXE, TARGET)).unwrap();
    package["format"] = Value::from(2);
    assert_eq!(
        Package::parse(&serde_json::to_vec(&package).unwrap()).unwrap_err(),
        PackageError::UnsupportedFormat(2)
    );
}
