//! Update bundles published in parts. The Forgejo update host sits behind a proxy that refuses
//! uploads over 100 MB, and a Linux AppImage is larger, so the publish scripts split such a
//! bundle into `<asset>.part1`, `.part2`, ... and list them under the platform's `parts` key. The
//! updater plugin can only fetch one URL, so the launcher fetches the parts, joins them, and checks
//! the bundle's signature itself before handing the bytes to the plugin's `install`, which does
//! not check it.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

/// The manifest is not signed, so these bound what a tampered one can make the launcher download
/// before the signature check refuses it.
pub const MAX_PARTS: usize = 8;
pub const MAX_TOTAL_BYTES: u64 = 1 << 30;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub url: Url,
    pub size: u64,
}

#[derive(Deserialize, PartialEq)]
struct RawPart {
    url: String,
    size: u64,
}

/// The parts of the platform entry the updater chose, found by its download URL, or `None` when
/// that bundle is published whole.
pub fn parts_for(manifest: &Value, download_url: &Url) -> Result<Option<Vec<Part>>, String> {
    let Some(platforms) = manifest.get("platforms").and_then(Value::as_object) else {
        return Ok(None);
    };
    let mut listed: Option<Vec<RawPart>> = None;
    for entry in platforms.values() {
        if entry.get("url").and_then(Value::as_str) != Some(download_url.as_str()) {
            continue;
        }
        let Some(parts) = entry.get("parts") else {
            continue;
        };
        // Counted before decoding, so an oversized list is refused without building it.
        let count = parts.as_array().map_or(0, Vec::len);
        if count == 0 || count > MAX_PARTS {
            return Err(format!(
                "An update must have 1 to {MAX_PARTS} parts, not {count}"
            ));
        }
        let parts = Vec::<RawPart>::deserialize(parts)
            .map_err(|error| format!("Invalid update parts: {error}"))?;
        // Several platform keys share one entry; differing lists for one URL mean a broken feed.
        match &listed {
            Some(earlier) if *earlier != parts => {
                return Err("The update feed lists different parts for one bundle".into());
            }
            _ => listed = Some(parts),
        }
    }
    let Some(listed) = listed else {
        return Ok(None);
    };
    if listed.is_empty() || listed.len() > MAX_PARTS {
        return Err(format!(
            "An update must have 1 to {MAX_PARTS} parts, not {}",
            listed.len()
        ));
    }
    let mut total = 0_u64;
    let mut parts = Vec::with_capacity(listed.len());
    for raw in listed {
        let url =
            Url::parse(&raw.url).map_err(|error| format!("Invalid update part URL: {error}"))?;
        // The parts come from the same host as the bundle URL the updater already accepted.
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.host_str() != download_url.host_str()
            || url.port_or_known_default() != download_url.port_or_known_default()
        {
            return Err(format!("Update part {url} is not on the update host"));
        }
        if raw.size == 0 {
            return Err(format!("Update part {url} is empty"));
        }
        total = total.saturating_add(raw.size);
        parts.push(Part {
            url,
            size: raw.size,
        });
    }
    if total > MAX_TOTAL_BYTES {
        return Err(format!("An update of {total} bytes is too large"));
    }
    if parts[0].url != *download_url {
        return Err("The first update part is not the bundle's URL".into());
    }
    Ok(Some(parts))
}

/// Checks the joined bundle as the updater plugin checks a whole one: the minisign signature
/// (both base64 text, as in the manifest and the Tauri config), then the version it was signed
/// for, which is only trusted once the signature over the trusted comment holds.
pub fn verify_bundle(
    bytes: &[u8],
    signature: &str,
    public_key: &str,
    version: &str,
) -> Result<(), String> {
    let decode = |text: &str, what: &str| {
        STANDARD
            .decode(text.trim())
            .ok()
            .and_then(|raw| String::from_utf8(raw).ok())
            .ok_or_else(|| format!("The update {what} is not base64 text"))
    };
    let key = PublicKey::decode(&decode(public_key, "key")?)
        .map_err(|error| format!("Invalid update key: {error}"))?;
    let signature = Signature::decode(&decode(signature, "signature")?)
        .map_err(|error| format!("Invalid update signature: {error}"))?;
    key.verify(bytes, &signature, true)
        .map_err(|error| format!("The update does not match its signature: {error}"))?;
    let signed = signature
        .trusted_comment()
        .split('\t')
        .find_map(|field| field.strip_prefix("version:"));
    if signed != Some(version) {
        return Err(format!("The update was not signed for version {version}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mochi_plugin_host::test_signer::TestKey;
    use serde_json::json;

    const BUNDLE: &str = "https://code.example/pkg/v1/MochiPrep_1.0.0_amd64.AppImage";

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn manifest(parts: Value) -> Value {
        let entry = json!({ "url": format!("{BUNDLE}.part1"), "signature": "x", "parts": parts });
        json!({ "platforms": {
            "linux-x86_64": entry.clone(),
            "linux-x86_64-appimage": entry,
            "windows-x86_64": { "url": "https://code.example/pkg/v1/setup.exe", "signature": "x" },
        }})
    }

    fn two_parts() -> Value {
        json!([
            { "url": format!("{BUNDLE}.part1"), "size": 3 },
            { "url": format!("{BUNDLE}.part2"), "size": 2 },
        ])
    }

    #[test]
    fn a_whole_bundle_has_no_parts() {
        let feed = manifest(two_parts());
        let found = parts_for(&feed, &url("https://code.example/pkg/v1/setup.exe")).unwrap();
        assert_eq!(found, None);
    }

    #[test]
    fn the_chosen_entry_yields_its_parts_in_order() {
        let found = parts_for(&manifest(two_parts()), &url(&format!("{BUNDLE}.part1")))
            .unwrap()
            .unwrap();
        assert_eq!(
            found,
            vec![
                Part {
                    url: url(&format!("{BUNDLE}.part1")),
                    size: 3
                },
                Part {
                    url: url(&format!("{BUNDLE}.part2")),
                    size: 2
                },
            ]
        );
    }

    #[test]
    fn parts_elsewhere_or_oversized_are_refused() {
        let first = url(&format!("{BUNDLE}.part1"));
        let refused = |parts: Value| parts_for(&manifest(parts), &first).unwrap_err();
        refused(json!([]));
        refused(json!([{ "url": format!("{BUNDLE}.part1"), "size": 0 }]));
        refused(json!([
            { "url": format!("{BUNDLE}.part1"), "size": 1 },
            { "url": "https://elsewhere.example/part2", "size": 1 },
        ]));
        refused(json!([
            { "url": format!("{BUNDLE}.part1"), "size": 1 },
            { "url": "http://code.example/pkg/v1/part2", "size": 1 },
        ]));
        refused(json!([
            { "url": format!("{BUNDLE}.part1"), "size": 1 },
            { "url": format!("{BUNDLE}.part2?x=1"), "size": 1 },
        ]));
        refused(json!([{ "url": format!("{BUNDLE}.part1"), "size": MAX_TOTAL_BYTES + 1 }]));
        // Sizes whose sum overflows are refused before anything is allocated for them.
        refused(json!([
            { "url": format!("{BUNDLE}.part1"), "size": u64::MAX },
            { "url": format!("{BUNDLE}.part2"), "size": u64::MAX },
        ]));
        let many: Vec<Value> = (1..=MAX_PARTS + 1)
            .map(|n| json!({ "url": format!("{BUNDLE}.part{n}"), "size": 1 }))
            .collect();
        refused(Value::from(many));
        // The first part must be the URL the updater checked and announced.
        refused(json!([
            { "url": format!("{BUNDLE}.part2"), "size": 1 },
            { "url": format!("{BUNDLE}.part1"), "size": 1 },
        ]));
    }

    #[test]
    fn keys_sharing_a_url_must_agree() {
        let mut feed = manifest(two_parts());
        feed["platforms"]["linux-x86_64"]["parts"][1]["size"] = json!(9);
        assert!(parts_for(&feed, &url(&format!("{BUNDLE}.part1"))).is_err());
    }

    fn signed(key: &TestKey, bytes: &[u8], version: &str) -> String {
        let comment = format!("timestamp:1764288000\tfile:MochiPrep.AppImage\tversion:{version}");
        STANDARD.encode(key.sign_with_comment(bytes, &comment))
    }

    #[test]
    fn the_joined_bundle_must_match_its_signature_and_version() {
        let key = TestKey::generate();
        let public = STANDARD.encode(key.public_key_text());
        let signature = signed(&key, b"whole bundle", "1.0.0");
        verify_bundle(b"whole bundle", &signature, &public, "1.0.0").unwrap();
        assert!(verify_bundle(b"whole bundl", &signature, &public, "1.0.0").is_err());
        assert!(verify_bundle(b"whole bundle", &signature, &public, "1.0.1").is_err());
        let other = STANDARD.encode(TestKey::generate().public_key_text());
        assert!(verify_bundle(b"whole bundle", &signature, &other, "1.0.0").is_err());
    }

    #[test]
    fn a_rewritten_signed_version_is_refused() {
        // The payload signature still holds, but the global signature over the trusted comment
        // does not: an older bundle cannot be passed off as a newer version.
        let key = TestKey::generate();
        let public = STANDARD.encode(key.public_key_text());
        let text = key.sign_with_comment(
            b"old bundle",
            "timestamp:1764288000\tfile:MochiPrep.AppImage\tversion:1.0.0",
        );
        let forged = STANDARD.encode(text.replace("version:1.0.0", "version:1.0.1"));
        assert!(verify_bundle(b"old bundle", &forged, &public, "1.0.1").is_err());
    }
}
