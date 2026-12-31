//! Checks a project's Homebrew formula against its release and the tap. Nothing
//! here writes, and the formula is only ever read as text.

use crate::{
    channel::{
        Action, NAME, PREFIX, REPOSITORY, Release, Source, Steps, Target, ThirdParty, Versions,
        WORKFLOW, order, pattern, read_text, third_party_files,
    },
    manifest::Result,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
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
    /// Its own tap instead of the common one.
    pub tap: Option<String>,
    /// The macOS app, for a project that has one.
    pub cask: Option<String>,
    #[serde(default)]
    pub versions: Versions,
    pub third_party: Option<ThirdParty>,
}

/// What a formula says about the files it installs.
struct Contents {
    tag: String,
    /// File name to SHA-256 of the released archives.
    archives: BTreeMap<String, String>,
    third_party: usize,
}

#[derive(Debug, Serialize)]
pub struct Verdict {
    pub project: String,
    pub tag: String,
    pub version: String,
    pub formula: String,
    pub sha256: String,
    pub tap_version: Option<String>,
    pub cask: Option<CaskVerdict>,
    /// The answer for formula and cask together.
    pub action: Action,
}

#[derive(Debug, Serialize)]
pub struct CaskVerdict {
    pub name: String,
    pub sha256: String,
    pub tap_version: Option<String>,
    pub action: Action,
}

/// The released files and the places in the tap they belong to.
pub struct Files<'a> {
    pub formula: &'a Path,
    pub tap_formula: &'a Path,
    pub cask: Option<(&'a Path, &'a Path)>,
}

struct Checked {
    text: String,
    sha256: String,
}

static BRANCH: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[a-z0-9][a-z0-9-]*$"));
// A statement, so that a URL inside a test block's strings does not count.
static URL_STATEMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*url\b"));
static URL: LazyLock<Regex> = LazyLock::new(|| pattern(r##"^\s*url "([^"#]+)"$"##));
// Keeps Homebrew from unpacking the file. Only a third party's file needs that.
static PACKED_URL: LazyLock<Regex> =
    LazyLock::new(|| pattern(r##"^\s*url "([^"#]+)", using: :nounzip$"##));
static SHA_STATEMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*sha256\b"));
static VERSION_STATEMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*version\b"));
static STATED_VERSION: LazyLock<Regex> = LazyLock::new(|| pattern(r##"^\s*version "([^"#]+)"$"##));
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
        let mut casks = BTreeSet::new();
        for project in &self.projects {
            if !NAME.is_match(&project.name)
                || !NAME.is_match(&project.formula)
                || !REPOSITORY.is_match(&project.source_repo)
                || !WORKFLOW.is_match(&project.release_workflow)
                || !PREFIX.is_match(&project.tag_prefix)
                || project.archives == 0
                || project
                    .tap
                    .as_ref()
                    .is_some_and(|tap| !REPOSITORY.is_match(tap))
                || project
                    .third_party
                    .as_ref()
                    .is_some_and(|folder| !folder.is_valid())
                || project
                    .cask
                    .as_ref()
                    .is_some_and(|cask| !NAME.is_match(cask))
            {
                return Err(format!(
                    "AR200 project {:?} has a malformed field",
                    project.name
                ));
            }
            if !names.insert(&project.name)
                || !formulas.insert((self.tap(project), &project.formula))
                || project
                    .cask
                    .as_ref()
                    .is_some_and(|cask| !casks.insert((self.tap(project), cask)))
            {
                return Err(format!(
                    "AR200 project {:?} or its formula or cask is declared twice",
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

    /// The repository that carries the project's formula.
    pub fn tap<'a>(&'a self, project: &'a Project) -> &'a str {
        project.tap.as_deref().unwrap_or(&self.tap.repository)
    }

    pub fn target<'a>(&self, project: &'a Project) -> Target<'a> {
        Target {
            channel: "homebrew",
            domain: self.tap(project).to_string(),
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
            .filter(|version| self.versions.accepts(version))
            .ok_or_else(|| {
                format!(
                    "AR201 tag {tag:?} is not {}{}",
                    self.tag_prefix,
                    self.versions.form()
                )
            })
    }

    /// Tag and file name of a release asset of this project.
    fn asset<'a>(&self, url: &'a str) -> Result<(&'a str, &'a str)> {
        let base = format!("https://github.com/{}/releases/download/", self.source_repo);
        url.strip_prefix(&base)
            .and_then(|rest| rest.split_once('/'))
            .filter(|(tag, name)| !tag.is_empty() && !name.is_empty() && !name.contains('/'))
            .ok_or_else(|| format!("AR202 {url} is not a release of this project"))
    }

    /// The file a url statement names, which is no release asset.
    fn third_party_file<'a>(&self, line: &'a str) -> Option<&'a str> {
        let folder = self.third_party.as_ref()?;
        let url = PACKED_URL.captures(line).or_else(|| URL.captures(line))?;
        let url = url.get(1)?.as_str();
        folder.holds(url).then_some(url)
    }

    /// The archives a formula installs from, all from one tag.
    fn contents(&self, text: &str) -> Result<Contents> {
        let mut tags = BTreeSet::new();
        let mut archives = BTreeMap::new();
        let mut third_party = BTreeSet::new();
        let mut pending: Option<String> = None;
        for line in text.lines() {
            if URL_STATEMENT.is_match(line) {
                let name = if let Some(url) = self.third_party_file(line) {
                    third_party.insert(url.to_string());
                    url
                } else {
                    let url = URL
                        .captures(line)
                        .and_then(|url| url.get(1))
                        .ok_or_else(|| format!("AR202 unreadable url statement: {line:?}"))?;
                    let (tag, name) = self.asset(url.as_str())?;
                    tags.insert(tag.to_string());
                    name
                };
                if let Some(name) = pending.replace(name.to_string()) {
                    return Err(format!("AR202 {name} carries no sha256"));
                }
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
        // Nobody but the project vouches for these, so they are counted apart
        // from the archives, whose checksums the release confirms.
        archives.retain(|name, _| !third_party.contains(name));
        Ok(Contents {
            tag: tags.pop_first().expect("exactly one tag"),
            archives,
            third_party: third_party.len(),
        })
    }

    fn formula(&self, tag: &str, digests: &BTreeMap<&str, &str>, path: &Path) -> Result<Checked> {
        let checked = released(path, &format!("{}.rb", self.formula), digests)?;
        let class = format!("class {} < Formula", class_name(&self.formula));
        if opening(&checked.text) != Some(class.as_str()) {
            return Err(format!("AR202 the formula does not start with {class:?}"));
        }
        let Contents {
            tag: named_tag,
            archives,
            third_party,
        } = self.contents(&checked.text)?;
        if named_tag != tag {
            return Err(format!("AR202 the formula of {tag} installs {named_tag}"));
        }
        third_party_files(self.third_party.as_ref(), third_party)
            .map_err(|error| format!("AR202 the formula {error}"))?;
        // Homebrew reads most versions from the URL, so this is optional.
        let version = self.version(tag)?;
        for line in checked
            .text
            .lines()
            .filter(|l| VERSION_STATEMENT.is_match(l))
        {
            if STATED_VERSION
                .captures(line)
                .is_none_or(|v| &v[1] != version)
            {
                return Err(format!("AR202 the formula of {tag} says {:?}", line.trim()));
            }
        }
        if archives.len() != self.archives {
            return Err(format!(
                "AR202 the formula names {} archives, expected {}",
                archives.len(),
                self.archives
            ));
        }
        for (name, sha) in &archives {
            if digests.get(name.as_str()) != Some(&sha.as_str()) {
                return Err(format!(
                    "AR202 the sha256 of {name} is not the released one"
                ));
            }
        }
        Ok(checked)
    }

    /// Tag, file name and SHA-256 of the one archive a cask installs. The
    /// version it states has to be the one of the tag.
    fn app(&self, text: &str) -> Result<(String, String, String)> {
        let one = |statement: &Regex, value: &Regex, what: &str| {
            let mut found = text.lines().filter(|line| statement.is_match(line));
            match (found.next(), found.next()) {
                (Some(line), None) => value
                    .captures(line)
                    .map(|captures| captures[1].to_string())
                    .ok_or_else(|| format!("AR202 unreadable {what} statement: {line:?}")),
                _ => Err(format!("AR202 the cask does not state exactly one {what}")),
            }
        };
        let version = one(&VERSION_STATEMENT, &STATED_VERSION, "version")?;
        let sha = one(&SHA_STATEMENT, &SHA, "sha256")?;
        let url = one(&URL_STATEMENT, &URL, "url")?;
        let (tag, name) = self.asset(&url)?;
        if self.version(tag)? != version {
            return Err(format!("AR202 the cask says {version}, but installs {tag}"));
        }
        Ok((tag.to_string(), name.to_string(), sha))
    }

    fn cask(
        &self,
        name: &str,
        tag: &str,
        digests: &BTreeMap<&str, &str>,
        path: &Path,
    ) -> Result<Checked> {
        let checked = released(path, &format!("{name}.rb"), digests)?;
        let start = format!("cask \"{name}\" do");
        if opening(&checked.text) != Some(start.as_str()) {
            return Err(format!("AR202 the cask does not start with {start:?}"));
        }
        let (named_tag, archive, sha) = self.app(&checked.text)?;
        if named_tag != tag {
            return Err(format!("AR202 the cask of {tag} installs {named_tag}"));
        }
        if digests.get(archive.as_str()) != Some(&sha.as_str()) {
            return Err(format!(
                "AR202 the sha256 of {archive} is not the released one"
            ));
        }
        Ok(checked)
    }
}

/// The released file, provided that it is the one GitHub measured.
fn released(path: &Path, asset: &str, digests: &BTreeMap<&str, &str>) -> Result<Checked> {
    let text = read_text(path, "AR202")?;
    let sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
    if digests.get(asset) != Some(&sha256.as_str()) {
        return Err(format!("AR202 {asset} differs from the release asset"));
    }
    Ok(Checked { text, sha256 })
}

/// The first line that is neither blank nor a comment.
fn opening(text: &str) -> Option<&str> {
    text.lines()
        .find(|line| !line.trim().is_empty() && !line.starts_with('#'))
}

/// Compares the released definitions with their release and with the tap.
pub fn check(
    project: &Project,
    tag: &str,
    release: &Release,
    files: &Files<'_>,
) -> Result<Verdict> {
    let version = project.version(tag)?;
    let digests = release.digests(tag)?;

    let formula = project.formula(tag, &digests, files.formula)?;
    let (formula_action, tap_version) = compare(
        version,
        "formula",
        &formula.text,
        files.tap_formula,
        |text| {
            project
                .version(&project.contents(text)?.tag)
                .map(str::to_string)
        },
    )?;
    let cask = match (&project.cask, &files.cask) {
        (None, None) => None,
        (Some(name), Some((released, in_tap))) => {
            let cask = project.cask(name, tag, &digests, released)?;
            let (action, tap_version) = compare(version, "cask", &cask.text, in_tap, |text| {
                project.version(&project.app(text)?.0).map(str::to_string)
            })?;
            Some(CaskVerdict {
                name: name.clone(),
                sha256: cask.sha256,
                tap_version,
                action,
            })
        }
        _ => return Err("AR202 the cask is declared, but not given, or the reverse".into()),
    };
    // One pull request carries both, so there is one answer for both.
    let action = match cask.as_ref().map(|cask| cask.action) {
        Some(action) if action != formula_action => Action::Update,
        _ => formula_action,
    };
    Ok(Verdict {
        project: project.name.clone(),
        tag: tag.to_string(),
        version: version.to_string(),
        formula: project.formula.clone(),
        sha256: formula.sha256,
        tap_version,
        cask,
        action,
    })
}

/// What the tap would have to change for this file, and what it carries now.
fn compare(
    version: &str,
    kind: &str,
    text: &str,
    in_tap: &Path,
    version_of: impl Fn(&str) -> Result<String>,
) -> Result<(Action, Option<String>)> {
    if fs::symlink_metadata(in_tap).is_err() {
        return Ok((Action::Create, None));
    }
    let current = read_text(in_tap, "AR203")?;
    let current_version = version_of(&current)?;
    let action = match order(version).cmp(&order(&current_version)) {
        _ if current == text => Action::Unchanged,
        Ordering::Greater => Action::Update,
        Ordering::Equal => {
            return Err(format!(
                "AR203 the tap carries a different {kind} for {version}"
            ));
        }
        Ordering::Less => {
            return Err(format!(
                "AR203 {version} is older than {current_version} in the tap"
            ));
        }
    };
    Ok((action, Some(current_version)))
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
            tap: None,
            cask: None,
            versions: Versions::Semantic,
            third_party: None,
        }
    }

    /// Checks a dated formula with a file of a third party.
    fn run_dated(
        revision: u32,
        edit: impl Fn(String) -> String,
        tap: Option<&str>,
    ) -> Result<Verdict> {
        let version = format!("20260529-r{revision}");
        let text = edit(dated(&version));
        let mut project = project();
        project.versions = Versions::DateRevision;
        project.third_party = Some(
            toml::Value::from("https://sdk.example.org/files/")
                .try_into()
                .unwrap(),
        );
        let folder = TempDir::new().unwrap();
        let (new, old) = (folder.path().join("new"), folder.path().join("old"));
        fs::write(&new, &text).unwrap();
        if let Some(tap) = tap {
            fs::write(&old, tap).unwrap();
        }
        let files = Files {
            formula: &new,
            tap_formula: &old,
            cask: None,
        };
        check(
            &project,
            &format!("v{version}"),
            &release(&version, &text),
            &files,
        )
    }

    fn dated(version: &str) -> String {
        formula(version, 'b')
            .replacen("\n", &format!("\n  version \"{version}\"\n"), 1)
            .replace("  test do", &format!(
                "  resource \"sdk\" do\n    url \"https://sdk.example.org/files/sdk.lha\", using: :nounzip\n    \
                 sha256 \"{}\"\n  end\n  test do", "e".repeat(64)))
    }

    #[test]
    fn follows_dates_and_revisions() {
        let action = |tap: Option<&str>| run_dated(10, |text| text, tap).unwrap().action;
        assert_eq!(action(None), Action::Create);
        assert_eq!(action(Some(&dated("20260529-r10"))), Action::Unchanged);
        // Numeric, not alphabetic: r10 follows r9, and a newer date wins.
        assert_eq!(action(Some(&dated("20260529-r9"))), Action::Update);
        assert_eq!(action(Some(&dated("20260101-r11"))), Action::Update);
        refused(
            run_dated(10, |text| text, Some(&dated("20260530-r1"))),
            "AR203",
            "older",
        );
        for tag in [
            "v20260529",
            "v20260529-r0",
            "v20260529-4",
            "v2026-r4",
            "v1.0.0",
        ] {
            assert!(!Versions::DateRevision.accepts(&tag[1..]), "{tag}");
        }
        refused(
            run("20260529-r4", "", &release("20260529-r4", ""), None),
            "AR201",
            "<major>",
        );
    }

    #[test]
    fn accepts_one_third_party_file_from_the_declared_folder_only() {
        let of = |from: &'static str, to: &'static str| {
            run_dated(4, move |text| text.replace(from, to), None)
        };
        assert!(of("nothing", "changes").is_ok());
        refused(
            of("sdk.example.org", "sdk.example.com"),
            "AR202",
            "unreadable url",
        );
        refused(
            of("/files/sdk.lha", "/files/../sdk.lha"),
            "AR202",
            "unreadable url",
        );
        refused(of(":nounzip", ":git"), "AR202", "unreadable url");
        refused(
            of(
                "https://sdk.example.org/files/sdk.lha\", using: :nounzip",
                "https://sdk.example.com/x\"",
            ),
            "AR202",
            "not a release",
        );
        refused(
            of(
                "  test do",
                "  url \"https://sdk.example.org/files/b\"\n  sha256 \"0000000000000000000000000000000000000000000000000000000000000000\"\n  test do",
            ),
            "AR202",
            "names 2 third party files",
        );
        refused(
            run_dated(
                4,
                |text| {
                    text.lines()
                        .filter(|l| !l.contains("sdk.") && !l.contains("eeee"))
                        .collect::<Vec<_>>()
                        .join("\n")
                },
                None,
            ),
            "AR202",
            "names 0 third party files",
        );
        refused(
            run_dated(4, |text| text.replace(&"e".repeat(64), "no_check"), None),
            "AR202",
            "unreadable sha256",
        );
        refused(
            of("version \"20260529-r4\"", "version \"20260529-r5\""),
            "AR202",
            "says",
        );
        for folder in [
            "http://a.example/",
            "https://a.example/x",
            "https://github.com/a/",
            "https://*/",
        ] {
            let folder: ThirdParty = toml::Value::from(folder).try_into().unwrap();
            assert!(!folder.is_valid(), "{folder:?}");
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
            &Files {
                formula: &candidate,
                tap_formula: &current,
                cask: None,
            },
        )
    }

    fn cask(version: &str, sha: char) -> String {
        format!(
            "# Generated.\ncask \"demo-app\" do\n  version \"{version}\"\n  sha256 \"{}\"\n\n  \
             url \"https://github.com/owner/demo-cli/releases/download/v{version}/app.zip\"\n  \
             name \"demo\"\n  app \"demo.app\"\nend\n",
            sha.to_string().repeat(64)
        )
    }

    /// Checks 1.1.0 with the given cask; the tap carries the two older files.
    fn run_cask(text: &str, tap_formula: Option<&str>, tap_cask: Option<&str>) -> Result<Verdict> {
        let mut project = project();
        project.cask = Some("demo-app".into());
        let formula = formula("1.1.0", 'b');
        let mut release = release("1.1.0", &formula);
        for (name, digest) in [
            ("app.zip", "d".repeat(64)),
            ("demo-app.rb", format!("{:x}", Sha256::digest(text))),
        ] {
            release.assets.push(Asset {
                name: name.into(),
                digest: Some(format!("sha256:{digest}")),
            });
        }
        let folder = TempDir::new().unwrap();
        let path = |name: &str| folder.path().join(name);
        fs::write(path("formula"), &formula).unwrap();
        fs::write(path("cask"), text).unwrap();
        for (name, text) in [("tap-formula", tap_formula), ("tap-cask", tap_cask)] {
            if let Some(text) = text {
                fs::write(path(name), text).unwrap();
            }
        }
        check(
            &project,
            "v1.1.0",
            &release,
            &Files {
                formula: &path("formula"),
                tap_formula: &path("tap-formula"),
                cask: Some((&path("cask"), &path("tap-cask"))),
            },
        )
    }

    #[test]
    fn answers_for_formula_and_cask_together() {
        let (new, old) = (cask("1.1.0", 'd'), cask("1.0.0", 'e'));
        let (new_formula, old_formula) = (formula("1.1.0", 'b'), formula("1.0.0", 'c'));
        let action = |formula: Option<&str>, cask: Option<&str>| {
            run_cask(&new, formula, cask).unwrap().action
        };
        assert_eq!(action(None, None), Action::Create);
        assert_eq!(action(Some(&new_formula), Some(&new)), Action::Unchanged);
        // A half finished tap is completed, whichever half is missing.
        assert_eq!(action(Some(&new_formula), Some(&old)), Action::Update);
        assert_eq!(action(Some(&old_formula), Some(&new)), Action::Update);
        assert_eq!(action(Some(&new_formula), None), Action::Update);
        let verdict = run_cask(&new, Some(&old_formula), Some(&old)).unwrap();
        assert_eq!(verdict.action, Action::Update);
        let cask = verdict.cask.unwrap();
        assert_eq!(cask.tap_version.as_deref(), Some("1.0.0"));
        assert_eq!(cask.sha256, format!("{:x}", Sha256::digest(&new)));
    }

    #[test]
    fn refuses_a_cask_that_does_not_match_release_or_tap() {
        let good = cask("1.1.0", 'd');
        let of = |text: &str| run_cask(text, None, None);
        refused(of(&cask("1.1.0", 'e')), "AR202", "not the released one");
        refused(of(&cask("1.0.0", 'd')), "AR202", "installs v1.0.0");
        refused(
            of(&good.replace("version \"1.1.0\"", "version \"1.2.0\"")),
            "AR202",
            "says 1.2.0",
        );
        refused(
            of(&good.replace("github.com/owner", "github.com/other")),
            "AR202",
            "not a release of this project",
        );
        refused(
            of(&good.replace("v1.1.0/", "v#{version}/")),
            "AR202",
            "unreadable url",
        );
        refused(
            of(&good.replace("sha256 \"", "sha256 arm: \"")),
            "AR202",
            "unreadable sha256",
        );
        refused(
            of(&good.replace("  name", "  url \"https://elsewhere\"\n  name")),
            "AR202",
            "exactly one url",
        );
        refused(
            of(&good.replace("demo-app", "other")),
            "AR202",
            "start with",
        );
        let tap = |text: &str| run_cask(&good, None, Some(text));
        refused(tap(&cask("1.2.0", 'e')), "AR203", "older");
        refused(tap(&cask("1.1.0", 'e')), "AR203", "different cask");
    }

    #[test]
    fn accepts_comments_before_the_class() {
        let text = format!("# typed: strict\n\n# Generated.\n{}", formula("1.0.0", 'b'));
        assert!(run("1.0.0", &text, &release("1.0.0", &text), None).is_ok());
        let code = format!("system \"x\"\n{}", formula("1.0.0", 'b'));
        refused(
            run("1.0.0", &code, &release("1.0.0", &code), None),
            "AR202",
            "start with",
        );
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
    fn a_project_may_have_its_own_tap() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("channels/homebrew.toml");
        let mut channel = Channel::load(&path).unwrap();
        let mut own = project();
        own.tap = Some("other/homebrew-tap".into());
        own.formula = channel.projects[0].formula.clone();
        let mut same = project();
        same.formula = own.formula.clone();
        channel.projects.push(own);
        assert!(channel.validate().is_ok());
        let own = channel.projects.last().unwrap();
        assert_eq!(channel.tap(own), "other/homebrew-tap");
        assert_eq!(channel.target(own).domain, "other/homebrew-tap");
        assert_eq!(
            channel.target(&channel.projects[0]).domain,
            channel.tap.repository
        );
        // Within one tap a formula has one owner.
        channel.projects.pop();
        channel.projects.push(same);
        assert!(channel.validate().is_err());
        channel.projects.pop();
        let mut malformed = project();
        malformed.tap = Some("other/../tap".into());
        channel.projects.push(malformed);
        assert!(channel.validate().is_err());
    }

    #[test]
    fn the_checked_in_channel_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("channels/homebrew.toml");
        let channel = Channel::load(&path).unwrap();
        assert!(channel.project("cnlman").is_ok());
        assert!(channel.project("unknown").is_err());
    }
}
