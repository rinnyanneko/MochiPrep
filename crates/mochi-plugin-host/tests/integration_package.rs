//! Integration packages go through the same signing, hash and target checks as exchange ones, and
//! neither kind can be installed as the other.

use mochi_plugin_host::package::{
    IntegrationPackage, Package, PackageError, PluginKind, Trust, TARGET,
};
use mochi_plugin_host::test_signer::{package_bytes, TestKey};
use mochi_plugin_host::{Installer, IntegrationInstaller};
use serde_json::{json, Value};

const EXE: &[u8] = b"a few bytes standing in for the plugin";

fn manifest() -> Value {
    json!({
        "kind": "integration",
        "id": "acme",
        "name": "Acme",
        "version": "1.0.0",
        "protocol_version": 1,
        "config_fields": [{ "name": "token", "label": "Bot token", "secret": true }],
        "domains": ["api.acme.test"],
        "scopes": ["notify"]
    })
}

fn exchange_manifest() -> String {
    include_str!("../../mochi-exchange-okx/manifest.json").to_string()
}

fn package(key: &TestKey, manifest: &Value) -> Vec<u8> {
    package_bytes(key, &manifest.to_string(), EXE, TARGET)
}

#[test]
fn an_integration_package_installs_and_verifies_before_start() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let trusted = key.public_key_text();
    let installer = IntegrationInstaller::new(dir.path());
    let bytes = package(&key, &manifest());
    let verified = installer
        .verify(
            &IntegrationPackage::parse(&bytes).unwrap(),
            Trust::Publisher(&trusted),
        )
        .unwrap();
    assert_eq!(verified.manifest().name, "Acme");
    let installed = installer.install(&verified, &bytes).unwrap();
    assert!(installed.dir.ends_with("acme/1.0.0"));
    let exe = installer
        .verify_before_start(&installed, Trust::Publisher(&trusted))
        .unwrap();
    assert_eq!(std::fs::read(exe).unwrap(), EXE);
}

#[test]
fn each_kind_is_refused_where_the_other_belongs() {
    let key = TestKey::generate();
    let error = Package::parse(&package(&key, &manifest())).unwrap_err();
    assert_eq!(error, PackageError::WrongKind(PluginKind::Integration));
    assert_eq!(
        error.to_string(),
        "This is an integration plugin. Install it in Settings > Integrations."
    );
    let okx = package_bytes(&key, &exchange_manifest(), EXE, TARGET);
    let error = IntegrationPackage::parse(&okx).unwrap_err();
    assert_eq!(error, PackageError::WrongKind(PluginKind::Exchange));
    assert_eq!(
        error.to_string(),
        "This is an exchange plugin. Install it in Settings > Exchanges."
    );
}

#[test]
fn an_unknown_kind_is_refused_by_both() {
    let key = TestKey::generate();
    for kind in [json!("theme"), json!(null), json!(7)] {
        let mut manifest = manifest();
        manifest["kind"] = kind.clone();
        let bytes = package(&key, &manifest);
        assert!(
            matches!(
                Package::parse(&bytes),
                Err(PackageError::InvalidManifest(_))
            ),
            "{kind}"
        );
        assert!(
            matches!(
                IntegrationPackage::parse(&bytes),
                Err(PackageError::InvalidManifest(_))
            ),
            "{kind}"
        );
    }
}

#[test]
fn an_installer_lists_only_its_own_kind() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let trusted = key.public_key_text();
    let exchanges = Installer::new(dir.path());
    let integrations = IntegrationInstaller::new(dir.path());

    let bytes = package(&key, &manifest());
    let parsed = IntegrationPackage::parse(&bytes).unwrap();
    let verified = integrations
        .verify(&parsed, Trust::Publisher(&trusted))
        .unwrap();
    integrations.install(&verified, &bytes).unwrap();
    let bytes = package_bytes(&key, &exchange_manifest(), EXE, TARGET);
    let parsed = Package::parse(&bytes).unwrap();
    let verified = exchanges
        .verify(&parsed, Trust::Publisher(&trusted))
        .unwrap();
    exchanges.install(&verified, &bytes).unwrap();

    let ids: Vec<_> = exchanges.installed().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, ["okx"]);
    let ids: Vec<_> = integrations.installed().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, ["acme"]);
}

#[test]
fn an_integration_cannot_take_an_exchange_id() {
    let key = TestKey::generate();
    for id in ["okx", "bybit", "binance"] {
        let mut manifest = manifest();
        manifest["id"] = json!(id);
        let error = IntegrationPackage::parse(&package(&key, &manifest)).unwrap_err();
        assert!(
            matches!(&error, PackageError::InvalidManifest(text) if text.contains("exchange")),
            "{id}: {error}"
        );
    }
}

#[test]
fn a_changed_integration_executable_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::generate();
    let trusted = key.public_key_text();
    let installer = IntegrationInstaller::new(dir.path());
    let bytes = package(&key, &manifest());
    let parsed = IntegrationPackage::parse(&bytes).unwrap();
    let verified = installer
        .verify(&parsed, Trust::Publisher(&trusted))
        .unwrap();
    let installed = installer.install(&verified, &bytes).unwrap();
    let exe = installer
        .verify_before_start(&installed, Trust::Publisher(&trusted))
        .unwrap();
    let mut changed = std::fs::read(&exe).unwrap();
    changed[3] ^= 1;
    std::fs::write(&exe, changed).unwrap();
    assert_eq!(
        installer
            .verify_before_start(&installed, Trust::Publisher(&trusted))
            .unwrap_err(),
        PackageError::ExecutableMismatch
    );
}

#[test]
fn an_integration_checks_its_own_protocol_version() {
    let key = TestKey::generate();
    let mut manifest = manifest();
    manifest["protocol_version"] = json!(2);
    let parsed = IntegrationPackage::parse(&package(&key, &manifest)).unwrap();
    assert_eq!(
        parsed
            .verify(Trust::Publisher(&key.public_key_text()))
            .unwrap_err(),
        PackageError::WrongProtocol {
            found: 2,
            expected: 1
        }
    );
}

/// Files that could not be put back after a failed change are still the only good ones.
#[test]
fn files_left_aside_survive_the_next_change() {
    let dir = tempfile::tempdir().unwrap();
    let installer = IntegrationInstaller::new(dir.path());
    let (files, aside) = (dir.path().join("acme"), dir.path().join(".replaced-acme"));
    std::fs::create_dir_all(aside.join("1.0.0")).unwrap();
    // What the failed change left in their place.
    std::fs::create_dir_all(files.join("2.0.0")).unwrap();
    installer.set_aside("acme").unwrap().finish(false);
    assert!(files.join("1.0.0").is_dir() && !files.join("2.0.0").exists());
    assert!(!aside.exists());
}
