//! Test support (test-seams only): signs packages the way `scripts/minisign.mjs` and
//! `scripts/plugin-package.mjs` do, with a key generated for the test and never saved.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use blake2::{Blake2b512, Digest};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::Value;

use crate::package::{sha256_hex, PACKAGE_FORMAT};

pub struct TestKey {
    pair: Ed25519KeyPair,
    key_id: [u8; 8],
}

impl TestKey {
    pub fn generate() -> TestKey {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("ed25519 key");
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("ed25519 key");
        let mut key_id = [0u8; 8];
        rng.fill(&mut key_id).expect("random key id");
        TestKey { pair, key_id }
    }

    /// The id as minisign prints it.
    pub fn key_id(&self) -> String {
        format!("{:016X}", u64::from_le_bytes(self.key_id))
    }

    pub fn public_key_text(&self) -> String {
        let mut bin = b"Ed".to_vec();
        bin.extend_from_slice(&self.key_id);
        bin.extend_from_slice(self.pair.public_key().as_ref());
        format!(
            "untrusted comment: minisign public key: {}\n{}\n",
            self.key_id(),
            STANDARD.encode(bin)
        )
    }

    /// A prehashed (`ED`) minisign signature text of `message`.
    pub fn sign(&self, message: &[u8]) -> String {
        self.sign_with_comment(message, "timestamp:1764288000\tfile:manifest.json")
    }

    /// As [`TestKey::sign`], with the given trusted comment (an updater bundle's carries its
    /// `version:`).
    pub fn sign_with_comment(&self, message: &[u8], trusted_comment: &str) -> String {
        let signature = self.pair.sign(&Blake2b512::digest(message));
        let mut global = signature.as_ref().to_vec();
        global.extend_from_slice(trusted_comment.as_bytes());
        let global = self.pair.sign(&global);
        let mut sig_box = b"ED".to_vec();
        sig_box.extend_from_slice(&self.key_id);
        sig_box.extend_from_slice(signature.as_ref());
        format!(
            "untrusted comment: signature from minisign secret key\n{}\ntrusted comment: {trusted_comment}\n{}\n",
            STANDARD.encode(sig_box),
            STANDARD.encode(global.as_ref())
        )
    }
}

/// A package signed by `key`: `static_manifest` (JSON without `executable_sha256` and `target`)
/// gains the executable's hash and `target`, as `scripts/plugin-package.mjs` adds them.
pub fn package_bytes(
    key: &TestKey,
    static_manifest: &str,
    executable: &[u8],
    target: &str,
) -> Vec<u8> {
    let mut manifest: Value = serde_json::from_str(static_manifest).expect("manifest JSON");
    manifest["executable_sha256"] = Value::from(sha256_hex(executable));
    manifest["target"] = Value::from(target);
    let manifest = format!(
        "{}\n",
        serde_json::to_string_pretty(&manifest).expect("manifest")
    );
    serde_json::to_vec(&serde_json::json!({
        "format": PACKAGE_FORMAT,
        "signature": key.sign(manifest.as_bytes()),
        "publisher_key": key.public_key_text(),
        "executable": STANDARD.encode(executable),
        "manifest": manifest,
    }))
    .expect("package JSON")
}
