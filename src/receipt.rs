//! One receipt per publication run, written for successes and failures alike.
//!
//! The inventory is measured inside the publish job. The receipt itself is
//! composed in a separate job that holds no publication credential.
use crate::{
    archive::{ArchiveState, StatePackage},
    manifest::{Manifest, Result},
    release_time,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub(crate) const SCHEMA_VERSION: u32 = 1;
/// The publish steps in the order they run. A name outside this list never
/// reaches a receipt.
const STEPS: [&str; 9] = [
    "build",
    "cosign",
    "fetch",
    "restore",
    "render",
    "sign",
    "inventory",
    "publish",
    "verify",
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub in_release_sha256: String,
    pub published_at: String,
    pub valid_until: String,
    pub package_count: usize,
    pub artifacts: Vec<Artifact>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub package: String,
    pub version: String,
    pub architecture: String,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Copy, Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Import,
    Retire,
    Resign,
}

#[derive(Copy, Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Failure,
    Cancelled,
}

/// What a client sees after the run.
#[derive(Copy, Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PublicState {
    /// The public bytes were read back and match.
    Verified,
    /// The run ended before the first write.
    Unchanged,
    /// The run ended during or after the writes. Somebody has to look.
    Unverified,
}

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub schema_version: u32,
    pub channel: &'static str,
    pub domain: String,
    pub operation: Operation,
    pub project: Option<String>,
    pub source_repo: Option<String>,
    pub result: Outcome,
    pub failed_step: Option<String>,
    pub public_state: PublicState,
    pub inventory: Option<Inventory>,
    pub run: Run,
    pub finished_at: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Run {
    pub repository: String,
    pub id: u64,
    pub attempt: u64,
    pub event: String,
    pub actor: String,
    pub commit: String,
    pub url: String,
}

pub struct Request<'a> {
    pub project: Option<&'a str>,
    pub retire_project: Option<&'a str>,
    pub preflight: &'a str,
    pub publish: &'a str,
    pub failed_step: Option<&'a str>,
    pub inventory: Option<Inventory>,
    pub run: Run,
    pub finished_epoch: u64,
}

pub fn inventory(
    manifest: &Manifest,
    archive_dir: &Path,
    project: Option<&str>,
    epoch: u64,
) -> Result<Inventory> {
    let dists = archive_dir.join("dists").join(&manifest.release.suite);
    let state: ArchiveState = serde_json::from_slice(&read(&dists.join("archive-state.json"))?)
        .map_err(|error| format!("AR180 cannot parse the archive state: {error}"))?;
    if let Some(project) = project {
        manifest.project(project)?;
    }
    let artifacts = state
        .packages
        .iter()
        .filter(|package| project == Some(package.project.as_str()))
        .map(artifact)
        .collect::<Vec<_>>();
    if project.is_some() && artifacts.is_empty() {
        return Err("AR180 the archive holds no package of the imported project".into());
    }
    let valid_until = epoch
        .checked_add(manifest.release.valid_until_days * 86_400)
        .ok_or_else(|| "AR180 Valid-Until overflow".to_string())?;
    Ok(Inventory {
        in_release_sha256: hex(&Sha256::digest(read(&dists.join("InRelease"))?)),
        published_at: release_time::rfc3339(epoch)?,
        valid_until: release_time::rfc3339(valid_until)?,
        package_count: state.packages.len(),
        artifacts,
    })
}

pub fn compose(manifest: &Manifest, request: Request<'_>) -> Result<Receipt> {
    let (operation, project) = match (request.project, request.retire_project) {
        (Some(_), Some(_)) => {
            return Err("AR181 an import and a retirement cannot share one run".into());
        }
        (Some(project), None) => (Operation::Import, Some(project)),
        (None, Some(project)) => (Operation::Retire, Some(project)),
        (None, None) => (Operation::Resign, None),
    };
    let source_repo = project
        .map(|name| {
            manifest
                .project(name)
                .map(|entry| entry.source_repo.clone())
        })
        .transpose()?;
    let (result, failed_step, public_state) =
        judge(request.preflight, request.publish, request.failed_step)?;
    if result == Outcome::Success && request.inventory.is_none() {
        return Err("AR181 a successful run must carry its inventory".into());
    }
    validate_run(&request.run)?;
    Ok(Receipt {
        schema_version: SCHEMA_VERSION,
        channel: "apt",
        domain: manifest.domain.host.clone(),
        operation,
        project: project.map(str::to_string),
        source_repo,
        result,
        failed_step,
        public_state,
        inventory: request.inventory,
        run: request.run,
        finished_at: release_time::rfc3339(request.finished_epoch)?,
    })
}

fn judge(
    preflight: &str,
    publish: &str,
    failed_step: Option<&str>,
) -> Result<(Outcome, Option<String>, PublicState)> {
    let preflight = outcome(preflight)?;
    if preflight != Some(Outcome::Success) {
        return Ok((
            preflight.unwrap_or(Outcome::Failure),
            Some("preflight".into()),
            PublicState::Unchanged,
        ));
    }
    let publish = outcome(publish)?.unwrap_or(Outcome::Failure);
    if publish == Outcome::Success {
        return match failed_step {
            None => Ok((publish, None, PublicState::Verified)),
            Some(step) => Err(format!("AR181 a successful run names failed step {step:?}")),
        };
    }
    // Without a named step nobody knows how far the run came, for example
    // after a lost runner. That is reported as unverified, never as unchanged.
    let Some(step) = failed_step else {
        return Ok((publish, None, PublicState::Unverified));
    };
    if !STEPS.contains(&step) {
        return Err(format!("AR181 unknown publish step {step:?}"));
    }
    let state = if matches!(step, "publish" | "verify") {
        PublicState::Unverified
    } else {
        PublicState::Unchanged
    };
    Ok((publish, Some(step.to_string()), state))
}

/// `skipped` yields `None`: the job never ran.
pub(crate) fn outcome(value: &str) -> Result<Option<Outcome>> {
    match value {
        "success" => Ok(Some(Outcome::Success)),
        "failure" => Ok(Some(Outcome::Failure)),
        "cancelled" => Ok(Some(Outcome::Cancelled)),
        "skipped" => Ok(None),
        other => Err(format!("AR181 unknown job result {other:?}")),
    }
}

pub(crate) fn validate_run(run: &Run) -> Result<()> {
    let commit = run.commit.len() == 40 && run.commit.bytes().all(|byte| byte.is_ascii_hexdigit());
    if run.id == 0 || run.attempt == 0 || !commit {
        return Err("AR181 the run identity is malformed".into());
    }
    Ok(())
}

fn artifact(package: &StatePackage) -> Artifact {
    Artifact {
        package: package.package.clone(),
        version: package.version.clone(),
        architecture: package.architecture.clone(),
        filename: package.filename.clone(),
        size: package.size,
        sha256: package.sha256.clone(),
    }
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(|error| format!("AR180 cannot read {}: {error}", path.display()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(preflight: &str, publish: &str, step: Option<&str>) -> (Outcome, PublicState) {
        let (outcome, _, public) = judge(preflight, publish, step).unwrap();
        (outcome, public)
    }

    #[test]
    fn a_receipt_tells_what_clients_see() {
        use Outcome::*;
        use PublicState::*;
        assert_eq!(state("success", "success", None), (Success, Verified));
        assert_eq!(state("failure", "skipped", None), (Failure, Unchanged));
        assert_eq!(state("cancelled", "skipped", None), (Cancelled, Unchanged));
        for step in [
            "build",
            "cosign",
            "fetch",
            "restore",
            "render",
            "sign",
            "inventory",
        ] {
            assert_eq!(
                state("success", "failure", Some(step)),
                (Failure, Unchanged)
            );
        }
        for step in ["publish", "verify"] {
            assert_eq!(
                state("success", "failure", Some(step)),
                (Failure, Unverified)
            );
        }
        assert_eq!(state("success", "failure", None), (Failure, Unverified));
        assert_eq!(state("success", "cancelled", None), (Cancelled, Unverified));
    }

    #[test]
    fn contradictions_are_refused() {
        assert!(judge("success", "success", Some("sign")).is_err());
        assert!(judge("success", "failure", Some("elsewhere")).is_err());
        assert!(judge("green", "success", None).is_err());
    }
}
