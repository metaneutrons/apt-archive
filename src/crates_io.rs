//! Checks what crates.io serves for a project's release. The hub never
//! publishes there: a project does that itself with a short-lived token, and
//! crates.io keeps the repository and commit that asked for it.

use crate::{
    channel::{
        Action, NAME, PREFIX, REPOSITORY, Release, Steps, Target, VERSION, pattern, read_text,
    },
    manifest::Result,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path, sync::LazyLock};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub projects: Vec<Project>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    pub source_repo: String,
    pub tag_prefix: String,
    /// Every crate the project publishes. All of them carry the tag's version.
    pub crates: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Verdict {
    pub project: String,
    pub tag: String,
    pub version: String,
    pub commit: String,
    pub crates: Vec<Crate>,
    /// Always unchanged: this channel only reads.
    pub action: Action,
}

#[derive(Debug, Serialize)]
pub struct Crate {
    pub name: String,
    pub sha256: String,
    pub run_id: String,
}

/// The answer of crates.io for one version, as far as it matters here.
#[derive(Deserialize)]
struct Answer {
    version: Version,
}

#[derive(Deserialize)]
struct Version {
    #[serde(rename = "crate")]
    name: String,
    num: String,
    yanked: bool,
    checksum: String,
    trustpub_data: Option<Origin>,
}

/// Set by crates.io from the identity token of the publishing run.
#[derive(Deserialize)]
struct Origin {
    provider: String,
    repository: String,
    run_id: String,
    sha: String,
}

static COMMIT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9a-f]{40}$"));

impl Channel {
    pub fn load(path: &Path) -> Result<Self> {
        let channel: Self = toml::from_str(&read_text(path, "AR300")?)
            .map_err(|error| format!("AR300 cannot parse {}: {error}", path.display()))?;
        let mut names = BTreeSet::new();
        let mut crates = BTreeSet::new();
        for project in &channel.projects {
            if !NAME.is_match(&project.name)
                || !REPOSITORY.is_match(&project.source_repo)
                || !PREFIX.is_match(&project.tag_prefix)
                || project.crates.is_empty()
                || !project.crates.iter().all(|name| NAME.is_match(name))
            {
                return Err(format!(
                    "AR300 project {:?} has a malformed field",
                    project.name
                ));
            }
            if !names.insert(&project.name)
                || !project.crates.iter().all(|name| crates.insert(name))
            {
                return Err(format!(
                    "AR300 project {:?} or one of its crates is declared twice",
                    project.name
                ));
            }
        }
        Ok(channel)
    }

    pub fn project(&self, name: &str) -> Result<&Project> {
        self.projects
            .iter()
            .find(|project| project.name == name)
            .ok_or_else(|| format!("AR300 project {name:?} is not declared"))
    }
}

impl Project {
    pub fn version<'a>(&self, tag: &'a str) -> Result<&'a str> {
        tag.strip_prefix(self.tag_prefix.as_str())
            .filter(|version| VERSION.is_match(version))
            .ok_or_else(|| {
                format!(
                    "AR301 tag {tag:?} is not {}<major>.<minor>.<patch>",
                    self.tag_prefix
                )
            })
    }

    pub fn target(&self) -> Target<'_> {
        Target {
            channel: "crates",
            domain: "crates.io".into(),
            source_repo: &self.source_repo,
            steps: Steps {
                preparing: &[],
                writing: &[],
            },
        }
    }
}

/// `served` holds `<crate>.json` and `<crate>.crate` for every crate.
pub fn check(
    project: &Project,
    tag: &str,
    commit: &str,
    release: &Release,
    served: &Path,
) -> Result<Verdict> {
    let version = project.version(tag)?;
    release.digests(tag)?;
    if !COMMIT.is_match(commit) {
        return Err(format!("AR302 {commit:?} is no commit"));
    }
    let crates = project
        .crates
        .iter()
        .map(|name| one(project, name, version, commit, served))
        .collect::<Result<Vec<_>>>()?;
    Ok(Verdict {
        project: project.name.clone(),
        tag: tag.into(),
        version: version.into(),
        commit: commit.into(),
        crates,
        action: Action::Unchanged,
    })
}

fn one(project: &Project, name: &str, version: &str, commit: &str, served: &Path) -> Result<Crate> {
    let text = read_text(&served.join(format!("{name}.json")), "AR302")?;
    let answer: Answer = serde_json::from_str(&text)
        .map_err(|error| format!("AR302 cannot read the answer for {name}: {error}"))?;
    let found = answer.version;
    if found.name != name || found.num != version {
        return Err(format!(
            "AR302 crates.io answered {} {} instead of {name} {version}",
            found.name, found.num
        ));
    }
    if found.yanked {
        return Err(format!("AR302 {name} {version} is yanked"));
    }
    let origin = found.trustpub_data.ok_or_else(|| {
        format!(
            "AR302 {name} {version} was published with a stored token, so its origin is unknown"
        )
    })?;
    if origin.provider != "github"
        || !origin.repository.eq_ignore_ascii_case(&project.source_repo)
        || origin.sha != commit
    {
        return Err(format!(
            "AR302 {name} {version} was published by {} {} at {}, not by {} at {commit}",
            origin.provider, origin.repository, origin.sha, project.source_repo
        ));
    }
    let archive = served.join(format!("{name}.crate"));
    let bytes = fs::read(&archive)
        .map_err(|error| format!("AR302 cannot read {}: {error}", archive.display()))?;
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if sha256 != found.checksum {
        return Err(format!(
            "AR302 the served archive of {name} {version} does not match its checksum"
        ));
    }
    Ok(Crate {
        name: name.into(),
        sha256,
        run_id: origin.run_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn project() -> Project {
        Project {
            name: "demo".into(),
            source_repo: "owner/demo".into(),
            tag_prefix: "v".into(),
            crates: vec!["demo-core".into()],
        }
    }

    fn judge(change: impl Fn(&mut Value)) -> Result<Verdict> {
        let served = TempDir::new().unwrap();
        fs::write(served.path().join("demo-core.crate"), b"abc").unwrap();
        let mut answer = json!({"version": {
            "crate": "demo-core", "num": "1.2.3", "yanked": false,
            "checksum": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "trustpub_data": {"provider": "github", "repository": "owner/demo",
                              "run_id": "7", "sha": COMMIT_A}
        }});
        change(&mut answer["version"]);
        fs::write(served.path().join("demo-core.json"), answer.to_string()).unwrap();
        let release = serde_json::from_value(json!({
            "tagName": "v1.2.3", "isDraft": false, "isPrerelease": false, "assets": []
        }))
        .unwrap();
        check(&project(), "v1.2.3", COMMIT_A, &release, served.path())
    }

    #[test]
    fn a_crate_from_the_tagged_commit_is_accepted() {
        let verdict = judge(|_| {}).unwrap();
        assert_eq!(verdict.action, Action::Unchanged);
        assert_eq!(verdict.crates[0].run_id, "7");
    }

    #[test]
    fn everything_else_is_refused() {
        let changes: [(&str, Value, &str); 7] = [
            ("/num", json!("1.2.2"), "instead of"),
            ("/crate", json!("other"), "instead of"),
            ("/yanked", json!(true), "yanked"),
            ("/checksum", json!("00"), "checksum"),
            ("/trustpub_data", Value::Null, "stored token"),
            ("/trustpub_data/repository", json!("fork/demo"), "not by"),
            ("/trustpub_data/sha", json!("b".repeat(40)), "not by"),
        ];
        for (pointer, value, message) in changes {
            let error = judge(|version| *version.pointer_mut(pointer).unwrap() = value.clone())
                .unwrap_err();
            assert!(error.contains(message), "{pointer}: {error}");
        }
    }
}
