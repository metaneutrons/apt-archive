//! What the release channels share: a published release, the comparison with a
//! public target, and the receipt of a publication.

use crate::{
    manifest::Result,
    receipt::{self, Outcome, PublicState, Run},
    release_time,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path, sync::LazyLock};

const MAX_FILE_BYTES: u64 = 256 * 1024;

#[derive(Debug, Deserialize, Serialize)]
pub struct Release {
    #[serde(rename = "tagName")]
    pub tag_name: String,
    #[serde(rename = "isDraft")]
    pub is_draft: bool,
    #[serde(rename = "isPrerelease")]
    pub is_prerelease: bool,
    pub assets: Vec<Asset>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Asset {
    pub name: String,
    pub digest: Option<String>,
}

#[derive(Copy, Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Create,
    Update,
    Unchanged,
}

/// The ref the release workflow ran on. The commit has to be the tagged one
/// either way.
#[derive(Copy, Clone, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Tag,
    Main,
}

impl Source {
    pub(crate) fn git_ref(self, tag: &str) -> String {
        match self {
            Self::Tag => format!("refs/tags/{tag}"),
            Self::Main => "refs/heads/main".into(),
        }
    }
}

/// The publish steps of one channel in the order they run. From the first of
/// `writing` on, the public target may have changed.
pub struct Steps {
    pub preparing: &'static [&'static str],
    pub writing: &'static [&'static str],
}

/// What a receipt says about the publication, apart from the run.
pub struct Target<'a> {
    pub channel: &'static str,
    /// The public target. The field shares its name with the archives' receipts.
    pub domain: String,
    pub source_repo: &'a str,
    pub steps: Steps,
}

/// The part of every verdict that a receipt relies on.
#[derive(Deserialize)]
struct Claims {
    project: String,
    tag: String,
    action: Action,
}

pub struct Request<'a> {
    pub project: &'a str,
    pub tag: &'a str,
    pub check: &'a str,
    pub publish: &'a str,
    pub failed_step: Option<&'a str>,
    pub verdict: Option<serde_json::Value>,
    pub pull_request: Option<u64>,
    pub run: Run,
    pub finished_epoch: u64,
}

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub schema_version: u32,
    pub channel: &'static str,
    pub domain: String,
    pub project: String,
    pub source_repo: String,
    pub tag: String,
    pub result: Outcome,
    pub failed_step: Option<String>,
    pub public_state: PublicState,
    pub verdict: Option<serde_json::Value>,
    pub pull_request: Option<u64>,
    pub run: Run,
    pub finished_at: String,
}

pub(crate) fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("static regular expression")
}

pub(crate) static NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[a-z0-9][a-z0-9-]{1,63}$"));
pub(crate) static REPOSITORY: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^[A-Za-z0-9_][A-Za-z0-9_.-]*/[A-Za-z0-9_][A-Za-z0-9_.-]*$"));
pub(crate) static WORKFLOW: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\.github/workflows/[A-Za-z0-9_-]+\.ya?ml$"));
pub(crate) static PREFIX: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:[a-z0-9][a-z0-9-]*-)?v?$"));
pub(crate) static VERSION: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$"));
static DATE_REVISION: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^[1-9][0-9]{7}-r[1-9][0-9]{0,3}$"));
static FOLDER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^https://[a-z0-9-]+(?:\.[a-z0-9-]+)+/(?:[A-Za-z0-9_-]+/)*$"));
static FILE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z0-9][A-Za-z0-9._-]*$"));

/// How a project numbers its releases.
#[derive(Copy, Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Versions {
    #[default]
    Semantic,
    /// A date and a revision, `20260529-r4`, for a project that follows
    /// somebody else's dated releases.
    DateRevision,
}

impl Versions {
    pub(crate) fn accepts(self, version: &str) -> bool {
        match self {
            Self::Semantic => VERSION.is_match(version),
            Self::DateRevision => DATE_REVISION.is_match(version),
        }
    }

    pub(crate) fn form(self) -> &'static str {
        match self {
            Self::Semantic => "<major>.<minor>.<patch>",
            Self::DateRevision => "<yyyymmdd>-r<revision>",
        }
    }
}

/// The folder on somebody else's server from which a package may fetch exactly
/// one file, which the project itself must not distribute.
#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct ThirdParty(String);

impl ThirdParty {
    pub(crate) fn is_valid(&self) -> bool {
        FOLDER.is_match(&self.0) && !self.0.starts_with("https://github.com/")
    }

    pub(crate) fn holds(&self, url: &str) -> bool {
        url.strip_prefix(&self.0)
            .is_some_and(|name| FILE.is_match(name))
    }
}

/// Whether the package fetches one such file where one is declared, and none otherwise.
pub(crate) fn third_party_files(declared: Option<&ThirdParty>, found: usize) -> Result<()> {
    let expected = usize::from(declared.is_some());
    if found == expected {
        return Ok(());
    }
    Err(format!(
        "names {found} third party files, expected {expected}"
    ))
}

impl Release {
    /// File name to SHA-256, as GitHub measured it, of a published stable release.
    pub(crate) fn digests(&self, tag: &str) -> Result<BTreeMap<&str, &str>> {
        if self.tag_name != tag || self.is_draft || self.is_prerelease {
            return Err(format!("AR201 {tag} is not a published stable release"));
        }
        Ok(self
            .assets
            .iter()
            .filter_map(|asset| {
                let digest = asset.digest.as_deref()?.strip_prefix("sha256:")?;
                Some((asset.name.as_str(), digest))
            })
            .collect())
    }
}

/// One receipt per publication run, for failures as well.
pub fn compose(target: Target<'_>, request: Request<'_>) -> Result<Receipt> {
    let action = request
        .verdict
        .as_ref()
        .map(|verdict| {
            let claims = Claims::deserialize(verdict)
                .map_err(|error| format!("AR204 cannot read the verdict: {error}"))?;
            if claims.project != request.project || claims.tag != request.tag {
                return Err("AR204 the verdict belongs to another request".to_string());
            }
            Ok(claims.action)
        })
        .transpose()?;
    let (result, failed_step, public_state) = judge(&target.steps, &request, action)?;
    receipt::validate_run(&request.run)?;
    Ok(Receipt {
        schema_version: receipt::SCHEMA_VERSION,
        channel: target.channel,
        domain: target.domain,
        project: request.project.to_string(),
        source_repo: target.source_repo.to_string(),
        tag: request.tag.to_string(),
        result,
        failed_step,
        public_state,
        verdict: request.verdict,
        pull_request: request.pull_request,
        run: request.run,
        finished_at: release_time::rfc3339(request.finished_epoch)?,
    })
}

fn judge(
    steps: &Steps,
    request: &Request<'_>,
    action: Option<Action>,
) -> Result<(Outcome, Option<String>, PublicState)> {
    let check = receipt::outcome(request.check)?;
    if check != Some(Outcome::Success) {
        return Ok((
            check.unwrap_or(Outcome::Failure),
            Some("check".into()),
            PublicState::Unchanged,
        ));
    }
    let unchanged =
        action.ok_or("AR204 a successful check must carry its verdict")? == Action::Unchanged;
    match receipt::outcome(request.publish)? {
        Some(Outcome::Success) if !unchanged => Ok((Outcome::Success, None, PublicState::Verified)),
        // The check itself read the public target and found the same bytes.
        None if unchanged => Ok((Outcome::Success, None, PublicState::Verified)),
        Some(Outcome::Success) | None => {
            Err("AR204 the publish result contradicts the verdict".into())
        }
        Some(result) => {
            let known = |list: &[&str]| request.failed_step.filter(|step| list.contains(step));
            // Without a known step nobody knows how far the run came.
            Ok(match known(steps.preparing) {
                Some(step) => (result, Some(step.into()), PublicState::Unchanged),
                None => (
                    result,
                    known(steps.writing).map(str::to_string),
                    PublicState::Unverified,
                ),
            })
        }
    }
}

pub(crate) fn order(version: &str) -> Vec<u32> {
    version
        .split('.')
        .flat_map(|part| part.split("-r"))
        .map(|part| part.parse().expect("validated version"))
        .collect()
}

pub(crate) fn read_text(path: &Path, code: &str) -> Result<String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("{code} cannot inspect {}: {error}", path.display()))?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{code} {} is not a regular file of acceptable size",
            path.display()
        ));
    }
    fs::read_to_string(path)
        .map_err(|error| format!("{code} cannot read {}: {error}", path.display()))
}
