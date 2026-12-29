//! Checks a project's Homebrew formula against its release and the tap. Nothing
//! here writes, and the formula is only ever read as text.

use crate::{
    channel::{
        Action, NAME, PREFIX, REPOSITORY, Release, Source, Steps, Target, VERSION, WORKFLOW, order,
        pattern, read_text,
    },
    manifest::Result,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::LazyLock,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub tap: Tap,
    pub projects: Vec<Project>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tap {
    pub repository: String,
    pub branch: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    pub source_repo: String,
    pub release_workflow: String,
    pub built_from: Source,
    pub tag_prefix: String,
    pub formula: String,
    pub archives: usize,
}

#[derive(Debug, Serialize)]
pub struct Verdict {
    pub project: String,
    pub tag: String,
    pub version: String,
    pub formula: String,
    pub sha256: String,
    pub tap_version: Option<String>,
    pub action: Action,
}

static BRANCH: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[a-z0-9][a-z0-9-]*$"));
// A statement, so that a URL inside a test block's strings does not count.
static URL_STATEMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*url\b"));
static URL: LazyLock<Regex> = LazyLock::new(|| pattern(r##"^\s*url "([^"#]+)"$"##));
static SHA_STATEMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*sha256\b"));
static SHA: LazyLock<Regex> = LazyLock::new(|| pattern(r#"^\s*sha256 "([0-9a-f]{64})"$"#));

impl Channel {
    pub fn load(path: &Path) -> Result<Self> {
        let channel: Self = toml::from_str(&read_text(path, "AR200")?)
            .map_err(|error| format!("AR200 cannot parse {}: {error}", path.display()))?;
        channel.validate()?;
        Ok(channel)
    }

    fn validate(&self) -> Result<()> {
        if !REPOSITORY.is_match(&self.tap.repository) || !BRANCH.is_match(&self.tap.branch) {
            return Err("AR200 the tap repository or branch is malformed".into());
        }
        if self.projects.is_empty() {
            return Err("AR200 no project declared".into());
        }
        let mut names = BTreeSet::new();
        let mut formulas = BTreeSet::new();
        for project in &self.projects {
            if !NAME.is_match(&project.name)
                || !NAME.is_match(&project.formula)
                || !REPOSITORY.is_match(&project.source_repo)
                || !WORKFLOW.is_match(&project.release_workflow)
                || !PREFIX.is_match(&project.tag_prefix)
                || project.archives == 0
            {
                return Err(format!(
                    "AR200 project {:?} has a malformed field",
                    project.name
                ));
            }
            if !names.insert(&project.name) || !formulas.insert(&project.formula) {
                return Err(format!(
                    "AR200 project {:?} or its formula is declared twice",
                    project.name
                ));
            }
        }
        Ok(())
    }

    pub fn project(&self, name: &str) -> Result<&Project> {
        self.projects
            .iter()
            .find(|project| project.name == name)
            .ok_or_else(|| format!("AR200 project {name:?} is not declared"))
    }

    pub fn target<'a>(&self, project: &'a Project) -> Target<'a> {
        Target {
            channel: "homebrew",
            domain: self.tap.repository.clone(),
            source_repo: &project.source_repo,
            steps: Steps {
                preparing: &["change", "token", "open", "wait"],
                writing: &["merge", "verify"],
            },
        }
    }
}

impl Project {
    pub fn version<'a>(&self, tag: &'a str) -> Result<&'a str> {
        tag.strip_prefix(self.tag_prefix.as_str())
            .filter(|version| VERSION.is_match(version))
            .ok_or_else(|| {
                format!(
                    "AR201 tag {tag:?} is not {}<major>.<minor>.<patch>",
                    self.tag_prefix
                )
            })
    }

    /// The archives a formula installs from: file name to SHA-256, all from one tag.
    fn archives(&self, text: &str) -> Result<(String, BTreeMap<String, String>)> {
        let base = format!("https://github.com/{}/releases/download/", self.source_repo);
        let mut tags = BTreeSet::new();
        let mut archives = BTreeMap::new();
        let mut pending: Option<String> = None;
        for line in text.lines() {
            if URL_STATEMENT.is_match(line) {
                let url = URL
                    .captures(line)
                    .ok_or_else(|| format!("AR202 unreadable url statement: {line:?}"))?;
                let (tag, name) = url[1]
                    .strip_prefix(&base)
                    .and_then(|rest| rest.split_once('/'))
                    .filter(|(tag, name)| {
                        !tag.is_empty() && !name.is_empty() && !name.contains('/')
                    })
                    .ok_or_else(|| format!("AR202 {} is not a release of this project", &url[1]))?;
                if let Some(name) = pending.replace(name.to_string()) {
                    return Err(format!("AR202 {name} carries no sha256"));
                }
                tags.insert(tag.to_string());
            } else if SHA_STATEMENT.is_match(line) {
                let sha = SHA
                    .captures(line)
                    .ok_or_else(|| format!("AR202 unreadable sha256 statement: {line:?}"))?;
                let name = pending
                    .take()
                    .ok_or_else(|| "AR202 a sha256 follows no url".to_string())?;
                if archives.insert(name.clone(), sha[1].to_string()).is_some() {
                    return Err(format!("AR202 {name} is named twice"));
                }
            }
        }
        if let Some(name) = pending {
            return Err(format!("AR202 {name} carries no sha256"));
        }
        if tags.len() != 1 {
            return Err(format!(
                "AR202 the formula names {} release tags instead of one",
                tags.len()
            ));
        }
        Ok((tags.pop_first().expect("exactly one tag"), archives))
    }
}

/// Compares the released formula with its release and with what the tap carries.
pub fn check(
    project: &Project,
    tag: &str,
    release: &Release,
    formula: &Path,
    tap_formula: &Path,
) -> Result<Verdict> {
    let version = project.version(tag)?;
    let digests = release.digests(tag)?;

    let text = read_text(formula, "AR202")?;
    let sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
    let asset = format!("{}.rb", project.formula);
    if digests.get(asset.as_str()) != Some(&sha256.as_str()) {
        return Err(format!("AR202 {asset} differs from the release asset"));
    }
    let class = format!("class {} < Formula", class_name(&project.formula));
    if text.lines().next() != Some(class.as_str()) {
        return Err(format!("AR202 the formula does not start with {class:?}"));
    }
    let (named_tag, archives) = project.archives(&text)?;
    if named_tag != tag {
        return Err(format!("AR202 the formula of {tag} installs {named_tag}"));
    }
    if archives.len() != project.archives {
        return Err(format!(
            "AR202 the formula names {} archives, expected {}",
            archives.len(),
            project.archives
        ));
    }
    for (name, sha) in &archives {
        if digests.get(name.as_str()) != Some(&sha.as_str()) {
            return Err(format!(
                "AR202 the sha256 of {name} is not the released one"
            ));
        }
    }

    let (action, tap_version) = if fs::symlink_metadata(tap_formula).is_err() {
        (Action::Create, None)
    } else {
        let current = read_text(tap_formula, "AR203")?;
        let (current_tag, _) = project.archives(&current)?;
        let current_version = project.version(&current_tag)?;
        let action = if current == text {
            Action::Unchanged
        } else {
            match order(version).cmp(&order(current_version)) {
                std::cmp::Ordering::Greater => Action::Update,
                std::cmp::Ordering::Equal => {
                    return Err(format!(
                        "AR203 the tap carries a different formula for {version}"
                    ));
                }
                std::cmp::Ordering::Less => {
                    return Err(format!(
                        "AR203 {version} is older than {current_version} in the tap"
                    ));
                }
            }
        };
        (action, Some(current_version.to_string()))
    };
    Ok(Verdict {
        project: project.name.clone(),
        tag: tag.to_string(),
        version: version.to_string(),
        formula: project.formula.clone(),
        sha256,
        tap_version,
        action,
    })
}

/// Homebrew derives the class from the file name: `ugos-cli` is `UgosCli`.
fn class_name(formula: &str) -> String {
    formula
        .split('-')
        .map(|part| {
            let (first, rest) = part.split_at(part.len().min(1));
            first.to_ascii_uppercase() + rest
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        channel::{Asset, Request, compose},
        receipt::{Outcome, PublicState, Run},
    };
    use tempfile::TempDir;

    fn project() -> Project {
        Project {
            name: "demo-cli".into(),
            source_repo: "owner/demo-cli".into(),
            release_workflow: ".github/workflows/release.yml".into(),
            built_from: Source::Tag,
            tag_prefix: "v".into(),
            formula: "demo-cli".into(),
            archives: 2,
        }
    }

    fn formula(version: &str, second: char) -> String {
        let base = "https://github.com/owner/demo-cli/releases/download";
        format!(
            "class DemoCli < Formula\n  homepage \"https://example.org\"\n  \
             url \"{base}/v{version}/one.tar.gz\"\n  sha256 \"{}\"\n  \
             url \"{base}/v{version}/two.tar.gz\"\n  sha256 \"{}\"\n  \
             test do\n    assert_equal \"https://example.org/x\", links\n  end\nend\n",
            "a".repeat(64),
            second.to_string().repeat(64)
        )
    }

    fn release(version: &str, text: &str) -> Release {
        let asset = |name: &str, digest: String| Asset {
            name: name.into(),
            digest: Some(format!("sha256:{digest}")),
        };
        Release {
            tag_name: format!("v{version}"),
            is_draft: false,
            is_prerelease: false,
            assets: vec![
                asset("one.tar.gz", "a".repeat(64)),
                asset("two.tar.gz", "b".repeat(64)),
                asset("demo-cli.rb", format!("{:x}", Sha256::digest(text))),
            ],
        }
    }

    fn run(version: &str, text: &str, release: &Release, tap: Option<&str>) -> Result<Verdict> {
        let temporary = TempDir::new().unwrap();
        let candidate = temporary.path().join("candidate.rb");
        let current = temporary.path().join("current.rb");
        fs::write(&candidate, text).unwrap();
        if let Some(tap) = tap {
            fs::write(&current, tap).unwrap();
        }
        check(
            &project(),
            &format!("v{version}"),
            release,
            &candidate,
            &current,
        )
    }

    fn refused(result: Result<Verdict>, code: &str, reason: &str) {
        let error = result.unwrap_err();
        assert!(error.starts_with(code) && error.contains(reason), "{error}");
    }

    #[test]
    fn tells_create_update_and_unchanged_apart() {
        let text = formula("1.10.0", 'b');
        let release = release("1.10.0", &text);
        let action = |tap: Option<&str>| run("1.10.0", &text, &release, tap).unwrap().action;
        assert_eq!(action(None), Action::Create);
        assert_eq!(action(Some(&text)), Action::Unchanged);
        // Numeric, not alphabetic: 1.10.0 follows 1.9.0.
        assert_eq!(action(Some(&formula("1.9.0", 'c'))), Action::Update);
    }

    #[test]
    fn refuses_a_downgrade_and_a_changed_formula_of_the_same_version() {
        let text = formula("1.9.0", 'b');
        let release = release("1.9.0", &text);
        let newer = formula("1.10.0", 'c');
        refused(
            run("1.9.0", &text, &release, Some(&newer)),
            "AR203",
            "older",
        );
        let changed = formula("1.9.0", 'c');
        refused(
            run("1.9.0", &text, &release, Some(&changed)),
            "AR203",
            "different formula",
        );
    }

    #[test]
    fn refuses_a_formula_that_does_not_match_its_release() {
        let good = formula("1.0.0", 'b');
        let of = |text: &str| run("1.0.0", text, &release("1.0.0", text), None);
        refused(
            run("1.0.0", &good, &release("1.0.0", "other"), None),
            "AR202",
            "differs from the release asset",
        );
        refused(of(&formula("1.0.0", 'c')), "AR202", "not the released one");
        refused(of(&formula("1.0.1", 'b')), "AR202", "installs v1.0.1");
        refused(
            of(&good.replacen("github.com/owner", "github.com/other", 1)),
            "AR202",
            "not a release of this project",
        );
        refused(
            of(&good.replacen("url \"", "url \"#{base}", 1)),
            "AR202",
            "unreadable url",
        );
        refused(
            of(&good.replacen("DemoCli", "Demo", 1)),
            "AR202",
            "start with",
        );
        let short = good.lines().filter(|line| !line.contains("two.tar"));
        let short = short.collect::<Vec<_>>().join("\n");
        refused(of(&short), "AR202", "follows no url");
    }

    #[test]
    fn refuses_drafts_prereleases_and_foreign_tags() {
        let text = formula("1.0.0", 'b');
        let mut draft = release("1.0.0", &text);
        draft.is_draft = true;
        refused(run("1.0.0", &text, &draft, None), "AR201", "stable");
        let mut staged = release("1.0.0", &text);
        staged.is_prerelease = true;
        refused(run("1.0.0", &text, &staged, None), "AR201", "stable");
        let other = release("1.0.1", &text);
        refused(run("1.0.0", &text, &other, None), "AR201", "stable");
        for tag in ["1.0.0", "v1.0", "v1.0.0-rc.1", "v01.0.0", "v1.0.0/x"] {
            assert!(project().version(tag).is_err(), "{tag}");
        }
    }

    #[test]
    fn a_receipt_tells_what_the_tap_shows() {
        let channel = Channel {
            tap: Tap {
                repository: "owner/homebrew-tap".into(),
                branch: "main".into(),
            },
            projects: vec![project()],
        };
        let text = formula("1.0.0", 'b');
        let judged = |check: &str, publish: &str, step: Option<&str>, tap: Option<&str>| {
            compose(
                channel.target(&channel.projects[0]),
                Request {
                    project: "demo-cli",
                    tag: "v1.0.0",
                    check,
                    publish,
                    failed_step: step,
                    verdict: (check == "success")
                        .then(|| run("1.0.0", &text, &release("1.0.0", &text), tap).unwrap())
                        .map(|verdict| serde_json::to_value(verdict).unwrap()),
                    pull_request: None,
                    run: Run {
                        repository: "owner/hub".into(),
                        id: 7,
                        attempt: 1,
                        event: "workflow_dispatch".into(),
                        actor: "owner".into(),
                        commit: "a".repeat(40),
                        url: "https://github.com/owner/hub/actions/runs/7/attempts/1".into(),
                    },
                    finished_epoch: 1_800_000_000,
                },
            )
            .map(|receipt| (receipt.result, receipt.public_state))
        };
        let same = Some(text.as_str());
        assert_eq!(
            judged("success", "success", None, None).unwrap(),
            (Outcome::Success, PublicState::Verified)
        );
        assert_eq!(
            judged("success", "skipped", None, same).unwrap(),
            (Outcome::Success, PublicState::Verified)
        );
        assert_eq!(
            judged("failure", "skipped", None, None).unwrap(),
            (Outcome::Failure, PublicState::Unchanged)
        );
        assert_eq!(
            judged("success", "failure", Some("wait"), None).unwrap(),
            (Outcome::Failure, PublicState::Unchanged)
        );
        for step in [Some("merge"), Some("verify"), Some("else"), None] {
            assert_eq!(
                judged("success", "failure", step, None).unwrap(),
                (Outcome::Failure, PublicState::Unverified)
            );
        }
        assert!(judged("success", "skipped", None, None).is_err());
        assert!(judged("success", "success", None, same).is_err());
    }

    #[test]
    fn the_checked_in_channel_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("channels/homebrew.toml");
        let channel = Channel::load(&path).unwrap();
        assert!(channel.project("cnlman").is_ok());
        assert!(channel.project("unknown").is_err());
    }
}
