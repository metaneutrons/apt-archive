//! A finished release that a private forge hands over. The hub cannot reach
//! such a forge, so the project puts the files into an inbox together with a
//! statement signed with its own handover key. Who holds that key vouches for
//! the release; no independent party confirms which run built it.

use crate::{
    channel::{Release, pattern, read_text},
    manifest::Result,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use regex::Regex;
use serde::Deserialize;
use std::{collections::BTreeSet, path::Path, sync::LazyLock};

/// Part of the signed text, so a signature made for anything else is worthless
/// here.
const TYPE: &str = "release-hub/handover/v1";

static COMMIT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9a-f]{40}$"));
static SHA256: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9a-f]{64}$"));
static FILE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z0-9][A-Za-z0-9._-]*$"));

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Statement {
    r#type: String,
    project: String,
    tag: String,
    commit: String,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    name: String,
    sha256: String,
}

pub fn key(encoded: &str) -> Option<VerifyingKey> {
    let bytes: [u8; 32] = STANDARD.decode(encoded).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// Checks the statement and returns the release it vouches for.
pub fn release(
    statement: &Path,
    signature: &Path,
    key: &VerifyingKey,
    project: &str,
    tag: &str,
) -> Result<Release> {
    let text = read_text(statement, "AR350")?;
    let signature = STANDARD
        .decode(read_text(signature, "AR350")?.trim())
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .ok_or("AR350 the signature of the handover is malformed")?;
    // Nothing in the statement is read before its signature holds.
    key.verify_strict(text.as_bytes(), &signature)
        .map_err(|_| format!("AR350 the handover is not signed with the key of {project}"))?;

    let statement: Statement = serde_json::from_str(&text)
        .map_err(|error| format!("AR350 cannot parse the handover: {error}"))?;
    for (field, found, expected) in [
        ("type", &statement.r#type, TYPE),
        ("project", &statement.project, project),
        ("tag", &statement.tag, tag),
    ] {
        if found != expected {
            return Err(format!(
                "AR350 {field} of the handover is {found:?}, expected {expected:?}"
            ));
        }
    }
    if !COMMIT.is_match(&statement.commit) {
        return Err("AR350 the handover names no commit".into());
    }
    let mut names = BTreeSet::new();
    for asset in &statement.assets {
        if !FILE.is_match(&asset.name)
            || !SHA256.is_match(&asset.sha256)
            || !names.insert(&asset.name)
        {
            return Err(format!("AR350 the handover lists {:?} wrongly", asset.name));
        }
    }
    Ok(Release {
        tag_name: statement.tag,
        is_draft: false,
        is_prerelease: false,
        assets: statement
            .assets
            .into_iter()
            .map(|asset| crate::channel::Asset {
                name: asset.name,
                digest: Some(format!("sha256:{}", asset.sha256)),
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::{Value, json};
    use std::fs;
    use tempfile::TempDir;

    fn statement() -> Value {
        json!({
            "type": TYPE, "project": "demo", "tag": "v1.0.0", "commit": "c".repeat(40),
            "assets": [{"name": "demo.dmg", "sha256": "a".repeat(64)}],
        })
    }

    fn read(signed: &Value, delivered: &Value, seed: u8) -> Result<Release> {
        let room = TempDir::new().unwrap();
        let (text, sig) = (room.path().join("text"), room.path().join("sig"));
        let signer = SigningKey::from_bytes(&[seed; 32]);
        let signature = signer.sign(signed.to_string().as_bytes());
        fs::write(&text, delivered.to_string()).unwrap();
        fs::write(&sig, format!("{}\n", STANDARD.encode(signature.to_bytes()))).unwrap();
        let known = SigningKey::from_bytes(&[1; 32]).verifying_key();
        release(&text, &sig, &known, "demo", "v1.0.0")
    }

    #[test]
    fn a_signed_statement_becomes_a_release() {
        let release = read(&statement(), &statement(), 1).unwrap();
        let digests = release.digests("v1.0.0").unwrap();
        assert_eq!(
            digests.get("demo.dmg").copied(),
            Some("a".repeat(64).as_str())
        );
    }

    #[test]
    fn a_foreign_key_or_a_changed_text_is_refused() {
        let error = read(&statement(), &statement(), 2).unwrap_err();
        assert!(error.contains("not signed with the key"), "{error}");
        let mut changed = statement();
        changed["assets"][0]["sha256"] = json!("b".repeat(64));
        let error = read(&statement(), &changed, 1).unwrap_err();
        assert!(error.contains("not signed with the key"), "{error}");
    }

    #[test]
    fn a_statement_for_something_else_is_refused() {
        let asset = json!({"name": "demo.dmg", "sha256": "a".repeat(64)});
        for (field, value) in [
            ("type", json!("release-hub/handover/v2")),
            ("project", json!("other")),
            ("tag", json!("v1.0.1")),
            ("commit", json!("main")),
            (
                "assets",
                json!([{"name": "../demo.dmg", "sha256": "a".repeat(64)}]),
            ),
            ("assets", json!([{"name": "demo.dmg", "sha256": "A"}])),
            ("assets", json!([asset, asset])),
            ("extra", json!(1)),
        ] {
            let mut other = statement();
            other[field] = value;
            let error = read(&other, &other, 1).unwrap_err();
            assert!(error.starts_with("AR350"), "{field}: {error}");
            assert!(!error.contains("not signed"), "{field}: {error}");
        }
    }
}
