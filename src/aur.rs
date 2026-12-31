//! Checks a project's AUR package against its release and the AUR. Nothing here
//! writes, and PKGBUILD, which is a shell script, is only ever read as text.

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
    pub projects: Vec<Project>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    pub source_repo: String,
    pub release_workflow: String,
    pub built_from: Source,
    pub tag_prefix: String,
    pub package: String,
    pub archives: usize,
    /// Allows the source archive GitHub makes from the tag. It is no release
    /// asset, so its checksum has to be measured.
    #[serde(default)]
    pub source_archive: bool,
    /// Release asset that becomes PKGBUILD. A repository with two packages is
    /// declared twice, and only one of them can use the plain name.
    #[serde(default = "plain_pkgbuild")]
    pub pkgbuild: String,
    /// A `date-revision` becomes pkgver and pkgrel.
    #[serde(default)]
    pub versions: Versions,
    pub third_party: Option<ThirdParty>,
}

fn plain_pkgbuild() -> String {
    "PKGBUILD".into()
}

#[derive(Debug, Serialize)]
pub struct Verdict {
    pub project: String,
    pub tag: String,
    pub package: String,
    pub version: String,
    pub pkgbuild_sha256: String,
    pub srcinfo_sha256: String,
    pub aur_version: Option<String>,
    pub action: Action,
}

/// PKGBUILD and the .SRCINFO generated from it.
pub struct Files<'a> {
    pub pkgbuild: &'a Path,
    pub srcinfo: &'a Path,
}

static SHA256: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9a-f]{64}$"));
static PKGREL: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[1-9][0-9]{0,3}$"));

static ASSET: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:[a-z0-9][a-z0-9-]*\.)?PKGBUILD(?:\.[a-z0-9][a-z0-9-]*)?$"));

static ADDRESS: LazyLock<Regex> = LazyLock::new(|| pattern(r#"[A-Za-z0-9+.-]*://[^\s"'<>()]*"#));

struct Numbers {
    version: String,
    pkgrel: u32,
}

/// What the AUR shows and installs, according to .SRCINFO.
struct Info {
    numbers: Numbers,
    tag: String,
    archives: BTreeMap<String, String>,
    third_party: Vec<String>,
    urls: Vec<String>,
}

impl Channel {
    pub fn load(path: &Path) -> Result<Self> {
        let channel: Self = toml::from_str(&read_text(path, "AR230")?)
            .map_err(|error| format!("AR230 cannot parse {}: {error}", path.display()))?;
        if channel.projects.is_empty() {
            return Err("AR230 no project declared".into());
        }
        let mut names = BTreeSet::new();
        let mut packages = BTreeSet::new();
        let mut assets = BTreeSet::new();
        for project in &channel.projects {
            if !NAME.is_match(&project.name)
                || !NAME.is_match(&project.package)
                || !REPOSITORY.is_match(&project.source_repo)
                || !WORKFLOW.is_match(&project.release_workflow)
                || !PREFIX.is_match(&project.tag_prefix)
                || project.archives == 0
                || !ASSET.is_match(&project.pkgbuild)
                || project
                    .third_party
                    .as_ref()
                    .is_some_and(|folder| !folder.is_valid())
            {
                return Err(format!(
                    "AR230 project {:?} has a malformed field",
                    project.name
                ));
            }
            if !names.insert(&project.name)
                || !packages.insert(&project.package)
                || !assets.insert((&project.source_repo, &project.pkgbuild))
            {
                return Err(format!(
                    "AR230 project {:?} or its package or PKGBUILD is declared twice",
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
            .ok_or_else(|| format!("AR230 project {name:?} is not declared"))
    }
}

impl Project {
    pub fn version<'a>(&self, tag: &'a str) -> Result<&'a str> {
        tag.strip_prefix(self.tag_prefix.as_str())
            .filter(|version| self.versions.accepts(version))
            .ok_or_else(|| {
                format!(
                    "AR231 tag {tag:?} is not {}{}",
                    self.tag_prefix,
                    self.versions.form()
                )
            })
    }

    /// Path of the tag's source archive below the repository.
    pub fn source_archive_path(tag: &str) -> String {
        format!("archive/refs/tags/{tag}.tar.gz")
    }

    pub fn target(&self) -> Target<'_> {
        Target {
            channel: "aur",
            domain: "aur.archlinux.org".into(),
            source_repo: &self.source_repo,
            steps: Steps {
                preparing: &["change"],
                writing: &["push", "verify"],
            },
        }
    }

    /// Tag and name of a source, from its path below the repository.
    fn source<'a>(&self, path: &'a str) -> Option<(&'a str, &'a str)> {
        if let Some(asset) = path.strip_prefix("releases/download/") {
            return asset.split_once('/').filter(|(tag, name)| {
                !tag.is_empty() && !name.is_empty() && !name.contains(['/', '#', '?'])
            });
        }
        let tag = path
            .strip_prefix("archive/refs/tags/")?
            .strip_suffix(".tar.gz")?;
        (self.source_archive && self.version(tag).is_ok()).then_some((tag, path))
    }

    fn info(&self, text: &str) -> Result<Info> {
        let mut fields: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let (key, value) = line
                .trim()
                .split_once(" = ")
                .ok_or_else(|| format!("AR232 unreadable .SRCINFO line: {line:?}"))?;
            fields.entry(key).or_default().push(value);
        }
        let one = |key: &str| match fields.get(key).map(Vec::as_slice) {
            Some([value]) => Ok(*value),
            _ => Err(format!("AR232 .SRCINFO does not name exactly one {key}")),
        };
        for key in ["pkgbase", "pkgname"] {
            if one(key)? != self.package {
                return Err(format!("AR232 {key} is not {}", self.package));
            }
        }
        let numbers = self
            .numbers(one("pkgver")?, one("pkgrel")?)
            .ok_or("AR232 pkgver or pkgrel is malformed")?;
        // An install script runs as root on the user's machine, and an epoch
        // overrides every version comparison. Neither is expected here.
        for key in ["install", "epoch"] {
            if fields.contains_key(key) {
                return Err(format!("AR232 the package declares {key:?}"));
            }
        }

        let repository = format!("https://github.com/{}/", self.source_repo);
        let mut tags = BTreeSet::new();
        let mut archives = BTreeMap::new();
        let mut urls = Vec::new();
        let mut third_party = Vec::new();
        for (key, sources) in &fields {
            let Some(suffix) = key.strip_prefix("source") else {
                if key.contains("sums") && !key.starts_with("sha256sums") {
                    return Err(format!("AR232 unexpected checksum field {key:?}"));
                }
                continue;
            };
            let sums = fields
                .get(format!("sha256sums{suffix}").as_str())
                .filter(|sums| sums.len() == sources.len())
                .ok_or_else(|| format!("AR232 {key} has no matching sha256sums"))?;
            for (source, sum) in sources.iter().zip(sums) {
                let url = source.split_once("::").map_or(*source, |(_, url)| url);
                if self
                    .third_party
                    .as_ref()
                    .is_some_and(|folder| folder.holds(url))
                {
                    // Nobody but the project vouches for this one, so at least
                    // it has to be pinned.
                    if !SHA256.is_match(sum) {
                        return Err(format!("AR232 {url} has no SHA-256"));
                    }
                    urls.push(url.to_string());
                    third_party.push(sum.to_string());
                    continue;
                }
                let (tag, name) = url
                    .strip_prefix(&repository)
                    .and_then(|path| self.source(path))
                    .ok_or_else(|| format!("AR232 {url} is not a release of this project"))?;
                tags.insert(tag.to_string());
                urls.push(url.to_string());
                if archives.insert(name.to_string(), sum.to_string()).is_some() {
                    return Err(format!("AR232 {name} is named twice"));
                }
            }
        }
        if tags.len() != 1 {
            return Err(format!(
                "AR232 the package names {} release tags instead of one",
                tags.len()
            ));
        }
        Ok(Info {
            numbers,
            tag: tags.pop_first().expect("exactly one tag"),
            archives,
            third_party,
            urls,
        })
    }

    /// The version the AUR shows today. Only its order matters: what an older
    /// release fetched is no reason to refuse the next one.
    fn published(&self, text: &str) -> Result<Numbers> {
        let one = |key: &str| {
            let assignment = format!("{key} = ");
            let mut found = text
                .lines()
                .filter_map(|line| line.trim().strip_prefix(assignment.as_str()));
            match (found.next(), found.next()) {
                (Some(value), None) => Ok(value),
                _ => Err(format!(
                    "AR233 the published .SRCINFO does not name exactly one {key}"
                )),
            }
        };
        if one("pkgbase")? != self.package {
            return Err(format!(
                "AR233 the AUR does not carry {} there",
                self.package
            ));
        }
        self.numbers(one("pkgver")?, one("pkgrel")?)
            .ok_or_else(|| "AR233 the published pkgver or pkgrel is malformed".into())
    }

    fn numbers(&self, version: &str, pkgrel: &str) -> Option<Numbers> {
        (self.versions.accepts(&self.released(version, pkgrel)) && PKGREL.is_match(pkgrel)).then(
            || Numbers {
                version: version.into(),
                pkgrel: pkgrel.parse().expect("validated pkgrel"),
            },
        )
    }

    /// The version of the release a package belongs to. A semantic version is
    /// pkgver alone, and pkgrel counts the packages made from it.
    fn released(&self, pkgver: &str, pkgrel: &str) -> String {
        match self.versions {
            Versions::Semantic => pkgver.to_string(),
            Versions::DateRevision => format!("{pkgver}-r{pkgrel}"),
        }
    }
}

impl Numbers {
    fn full_version(&self) -> String {
        format!("{}-{}", self.version, self.pkgrel)
    }

    fn compare(&self, other: &Self) -> Ordering {
        (order(&self.version), self.pkgrel).cmp(&(order(&other.version), other.pkgrel))
    }
}

impl Info {
    /// .SRCINFO is what the AUR displays, PKGBUILD is what gets executed. Both
    /// have to say the same.
    fn matches(&self, project: &Project, pkgbuild: &str) -> Result<()> {
        for (key, value) in [
            ("pkgname", project.package.clone()),
            ("pkgver", self.numbers.version.clone()),
            ("pkgrel", self.numbers.pkgrel.to_string()),
        ] {
            let assignment = format!("{key}=");
            let mut found = pkgbuild
                .lines()
                .filter_map(|line| line.trim_start().strip_prefix(assignment.as_str()));
            if found.next() != Some(value.as_str()) || found.next().is_some() {
                return Err(format!("AR232 PKGBUILD does not set {key} once to {value}"));
            }
        }
        for text in self
            .urls
            .iter()
            .chain(self.archives.values())
            .chain(&self.third_party)
        {
            if !pkgbuild.contains(text.as_str()) {
                return Err(format!("AR232 PKGBUILD does not contain {text}"));
            }
        }
        // Besides its sources, PKGBUILD may name the project and its owner.
        let owner = project.source_repo.split('/').next().unwrap_or_default();
        let known = [
            format!("https://github.com/{owner}"),
            format!("https://github.com/{}", project.source_repo),
        ];
        for address in ADDRESS.find_iter(pkgbuild).map(|found| found.as_str()) {
            if !known.iter().chain(&self.urls).any(|url| url == address) {
                return Err(format!(
                    "AR232 PKGBUILD names {address}, which .SRCINFO does not"
                ));
            }
        }
        Ok(())
    }
}

/// Compares the released package with its release and with what the AUR has.
pub fn check(
    project: &Project,
    tag: &str,
    release: &Release,
    source_archive: Option<&Path>,
    released: &Files<'_>,
    current: &Files<'_>,
) -> Result<Verdict> {
    let version = project.version(tag)?;
    let digests = release.digests(tag)?;
    let pkgbuild = read_text(released.pkgbuild, "AR232")?;
    let srcinfo = read_text(released.srcinfo, "AR232")?;
    let digest = |text: &str| format!("{:x}", Sha256::digest(text.as_bytes()));
    // GitHub renames an asset with a leading dot, so .SRCINFO has another name.
    for (asset, text) in [
        (project.pkgbuild.clone(), &pkgbuild),
        (format!("{}.SRCINFO", project.name), &srcinfo),
    ] {
        if digests.get(asset.as_str()) != Some(&digest(text).as_str()) {
            return Err(format!("AR232 {asset} differs from the release asset"));
        }
    }
    let info = project.info(&srcinfo)?;
    info.matches(project, &pkgbuild)?;
    third_party_files(project.third_party.as_ref(), info.third_party.len())
        .map_err(|error| format!("AR232 the package {error}"))?;
    if project.released(&info.numbers.version, &info.numbers.pkgrel.to_string()) != version
        || info.tag != tag
    {
        return Err(format!(
            "AR232 the package of {tag} is {} from {}",
            info.numbers.version, info.tag
        ));
    }
    if info.archives.len() != project.archives {
        return Err(format!(
            "AR232 the package names {} archives, expected {}",
            info.archives.len(),
            project.archives
        ));
    }
    let measured = source_archive
        .map(|path| {
            fs::read(path)
                .map(|bytes| format!("{:x}", Sha256::digest(bytes)))
                .map_err(|error| format!("AR232 cannot read {}: {error}", path.display()))
        })
        .transpose()?;
    let source_archive_path = Project::source_archive_path(tag);
    for (name, sha) in &info.archives {
        if *name == source_archive_path {
            if measured.as_ref() != Some(sha) {
                return Err(format!("AR232 the sha256 of {name} is not the served one"));
            }
            continue;
        }
        if digests.get(name.as_str()) != Some(&sha.as_str()) {
            return Err(format!(
                "AR232 the sha256 of {name} is not the released one"
            ));
        }
    }

    let present =
        [current.pkgbuild, current.srcinfo].map(|path| fs::symlink_metadata(path).is_ok());
    let (action, aur_version) = match present {
        [false, false] => (Action::Create, None),
        [true, true] => {
            let old_srcinfo = read_text(current.srcinfo, "AR233")?;
            let old = project.published(&old_srcinfo)?;
            let same = old_srcinfo == srcinfo && read_text(current.pkgbuild, "AR233")? == pkgbuild;
            let action = match info.numbers.compare(&old) {
                _ if same => Action::Unchanged,
                Ordering::Greater => Action::Update,
                Ordering::Equal => {
                    return Err(format!(
                        "AR233 the AUR carries different files for {}",
                        info.numbers.full_version()
                    ));
                }
                Ordering::Less => {
                    return Err(format!(
                        "AR233 {} is older than {} in the AUR",
                        info.numbers.full_version(),
                        old.full_version()
                    ));
                }
            };
            (action, Some(old.full_version()))
        }
        _ => return Err("AR233 the AUR repository lacks PKGBUILD or .SRCINFO".into()),
    };
    Ok(Verdict {
        project: project.name.clone(),
        tag: tag.to_string(),
        package: project.package.clone(),
        version: info.numbers.full_version(),
        pkgbuild_sha256: digest(&pkgbuild),
        srcinfo_sha256: digest(&srcinfo),
        aur_version,
        action,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::Asset;
    use tempfile::TempDir;

    fn project() -> Project {
        Project {
            name: "demo".into(),
            source_repo: "owner/demo".into(),
            release_workflow: ".github/workflows/release.yml".into(),
            built_from: Source::Tag,
            tag_prefix: "v".into(),
            package: "demo-bin".into(),
            archives: 2,
            source_archive: false,
            pkgbuild: plain_pkgbuild(),
            versions: Versions::Semantic,
            third_party: None,
        }
    }

    /// The package of a dated release, which also fetches a third party's file.
    fn dated(date: &str, revision: u32) -> (String, String) {
        let (pkgbuild, srcinfo) = files(date, revision);
        let (from, to) = (format!("/v{date}/"), format!("/v{date}-r{revision}/"));
        let (sdk, sum) = ("https://sdk.example.org/files/sdk.lha", "e".repeat(64));
        (
            format!(
                "{}source=(\"sdk.lha::{sdk}\")\nsha256sums=('{sum}')\n",
                pkgbuild.replace(&from, &to)
            ),
            srcinfo.replace(&from, &to).replace(
                "\n\npkgname",
                &format!("\n\tsource = sdk.lha::{sdk}\n\tsha256sums = {sum}\n\npkgname"),
            ),
        )
    }

    fn run_dated(
        tag: &str,
        new: &(String, String),
        old: Option<&(String, String)>,
    ) -> Result<Verdict> {
        let mut project = project();
        project.versions = Versions::DateRevision;
        project.third_party = Some(
            toml::Value::from("https://sdk.example.org/files/")
                .try_into()
                .unwrap(),
        );
        run_for(&project, tag, new, old)
    }

    #[test]
    fn a_dated_release_becomes_pkgver_and_pkgrel() {
        let new = dated("20260529", 10);
        let action =
            |old: Option<&(String, String)>| run_dated("v20260529-r10", &new, old).unwrap().action;
        assert_eq!(action(None), Action::Create);
        assert_eq!(action(Some(&new)), Action::Unchanged);
        assert_eq!(action(Some(&dated("20260529", 9))), Action::Update);
        assert_eq!(action(Some(&dated("20260101", 11))), Action::Update);
        let verdict = run_dated("v20260529-r10", &new, None).unwrap();
        assert_eq!(verdict.version, "20260529-10");
        let refused = |tag: &str, new: &(String, String), old: Option<&(String, String)>| {
            run_dated(tag, new, old).unwrap_err()
        };
        assert!(refused("v20260529-r10", &new, Some(&dated("20260530", 1))).contains("older"));
        // The revision is part of the release, so another pkgrel is another release.
        assert!(refused("v20260529-r9", &new, None).contains("the package of v20260529-r9"));
        assert!(refused("v1.0.0", &files("1.0.0", 1), None).contains("<revision>"));
        assert!(
            run("v20260529-r10", &new, None)
                .unwrap_err()
                .contains("<major>")
        );
    }

    #[test]
    fn accepts_one_pinned_third_party_file_only() {
        let (pkgbuild, srcinfo) = dated("20260529", 4);
        let of = |from: &str, to: &str| {
            run_dated(
                "v20260529-r4",
                &(pkgbuild.replace(from, to), srcinfo.replace(from, to)),
                None,
            )
        };
        let refused = |from: &str, to: &str| of(from, to).unwrap_err();
        assert!(of("nothing", "changes").is_ok());
        assert!(refused("sdk.example.org", "sdk.example.com").contains("not a release"));
        assert!(refused("/files/sdk", "/files/../sdk").contains("not a release"));
        assert!(refused(&"e".repeat(64), "SKIP").contains("no SHA-256"));
        // The script pins another checksum than the page shows.
        let script = pkgbuild.replace(&"e".repeat(64), &"f".repeat(64));
        assert!(
            run_dated("v20260529-r4", &(script, srcinfo.clone()), None)
                .unwrap_err()
                .contains("does not contain")
        );
        let second = srcinfo.replace(
            &format!("\tsha256sums = {}", "e".repeat(64)),
            &format!("\tsource = https://sdk.example.org/files/b\n\tsha256sums = {0}\n\tsha256sums = {0}", "e".repeat(64)),
        );
        let script = format!("{pkgbuild}# https://sdk.example.org/files/b\n");
        assert!(
            run_dated("v20260529-r4", &(script, second), None)
                .unwrap_err()
                .contains("names 2 third party files")
        );
        let mut project = project();
        project.third_party = Some(
            toml::Value::from("https://sdk.example.org/files/")
                .try_into()
                .unwrap(),
        );
        assert!(
            run_for(&project, "v1.0.0", &files("1.0.0", 1), None)
                .unwrap_err()
                .contains("names 0 third party files")
        );
    }

    fn files(version: &str, pkgrel: u32) -> (String, String) {
        let url = |arch: &str| {
            format!("https://github.com/owner/demo/releases/download/v{version}/{arch}.tar.gz")
        };
        let (one, two) = ("a".repeat(64), "b".repeat(64));
        let pkgbuild = format!(
            "pkgname=demo-bin\npkgver={version}\npkgrel={pkgrel}\nurl=\"https://github.com/owner/demo\"\n\
             source_x86_64=(\"x.tar.gz::{}\")\nsource_aarch64=(\"{}\")\n\
             sha256sums_x86_64=('{one}')\nsha256sums_aarch64=('{two}')\n",
            url("x86_64"),
            url("aarch64")
        );
        let srcinfo = format!(
            "pkgbase = demo-bin\n\tpkgver = {version}\n\tpkgrel = {pkgrel}\n\turl = https://github.com/owner/demo\n\
             \tsource_x86_64 = x.tar.gz::{}\n\tsha256sums_x86_64 = {one}\n\
             \tsource_aarch64 = {}\n\tsha256sums_aarch64 = {two}\n\npkgname = demo-bin\n",
            url("x86_64"),
            url("aarch64")
        );
        (pkgbuild, srcinfo)
    }

    fn run(tag: &str, new: &(String, String), old: Option<&(String, String)>) -> Result<Verdict> {
        run_for(&project(), tag, new, old)
    }

    fn run_for(
        project: &Project,
        tag: &str,
        new: &(String, String),
        old: Option<&(String, String)>,
    ) -> Result<Verdict> {
        let asset = |name: &str, digest: String| Asset {
            name: name.into(),
            digest: Some(format!("sha256:{digest}")),
        };
        let release = Release {
            tag_name: tag.into(),
            is_draft: false,
            is_prerelease: false,
            assets: vec![
                asset("x86_64.tar.gz", "a".repeat(64)),
                asset("aarch64.tar.gz", "b".repeat(64)),
                asset("PKGBUILD", format!("{:x}", Sha256::digest(&new.0))),
                asset("demo.SRCINFO", format!("{:x}", Sha256::digest(&new.1))),
            ],
        };
        let folder = TempDir::new().unwrap();
        let path = |name: &str| folder.path().join(name);
        fs::write(path("P"), &new.0).unwrap();
        fs::write(path("S"), &new.1).unwrap();
        if let Some(old) = old {
            fs::write(path("old-P"), &old.0).unwrap();
            fs::write(path("old-S"), &old.1).unwrap();
        }
        let (new_p, new_s, old_p, old_s) = (path("P"), path("S"), path("old-P"), path("old-S"));
        check(
            project,
            tag,
            &release,
            None,
            &Files {
                pkgbuild: &new_p,
                srcinfo: &new_s,
            },
            &Files {
                pkgbuild: &old_p,
                srcinfo: &old_s,
            },
        )
    }

    #[test]
    fn tells_create_update_and_unchanged_apart() {
        let new = files("1.10.0", 1);
        let older = files("1.9.0", 3);
        let action = |old| run("v1.10.0", &new, old).unwrap().action;
        assert_eq!(action(None), Action::Create);
        assert_eq!(action(Some(&older)), Action::Update);
        assert_eq!(action(Some(&new)), Action::Unchanged);
        let verdict = run("v1.10.0", &files("1.10.0", 2), Some(&new)).unwrap();
        assert_eq!(verdict.action, Action::Update);
        assert_eq!(verdict.version, "1.10.0-2");
        assert_eq!(verdict.aur_version.as_deref(), Some("1.10.0-1"));
    }

    #[test]
    fn refuses_older_and_silently_changed_packages() {
        let new = files("1.0.0", 1);
        let refused = |old: &(String, String)| run("v1.0.0", &new, Some(old)).unwrap_err();
        assert!(refused(&files("1.0.1", 1)).contains("older"));
        assert!(refused(&files("1.0.0", 2)).contains("older"));
        let mut changed = new.clone();
        changed.0.push_str("# note\n");
        assert!(refused(&changed).contains("different files"));
    }

    #[test]
    fn takes_over_a_package_with_other_sources() {
        let new = files("1.0.1", 1);
        let (pkgbuild, srcinfo) = files("1.0.0", 1);
        let raw =
            "\tsource = demo.service::https://raw.example.org/demo.service\n\tsha256sums = SKIP\n";
        let old = (
            pkgbuild,
            srcinfo.replace("\n\npkgname", &format!("\n{raw}\npkgname")),
        );
        let verdict = run("v1.0.1", &new, Some(&old)).unwrap();
        assert_eq!(verdict.action, Action::Update);
        assert_eq!(verdict.aur_version.as_deref(), Some("1.0.0-1"));
        // The next version itself gets no such licence.
        assert!(run("v1.0.0", &old, None).is_err());
        let refused = |from: &str, to: &str| {
            let old = (old.0.clone(), old.1.replace(from, to));
            run("v1.0.1", &new, Some(&old)).unwrap_err()
        };
        assert!(refused("pkgbase = demo-bin", "pkgbase = other").contains("does not carry"));
        assert!(refused("pkgver = 1.0.0", "pkgver = 1.0").contains("malformed"));
        assert!(refused("\tpkgrel = 1\n", "").contains("exactly one pkgrel"));
    }

    #[test]
    fn refuses_a_package_that_does_not_match_its_release() {
        let good = files("1.0.0", 1);
        let refused = |pkgbuild: &str, srcinfo: &str| {
            run("v1.0.0", &(pkgbuild.into(), srcinfo.into()), None).unwrap_err()
        };
        assert!(run("v1.0.1", &good, None).is_err());
        assert!(run("v1.0.0-rc.1", &good, None).is_err());
        let sha = "a".repeat(64);
        let other = "c".repeat(64);
        // Both files agree with each other, but not with the release.
        assert!(
            refused(&good.0.replace(&sha, &other), &good.1.replace(&sha, &other))
                .contains("not the released one")
        );
        // The displayed data is fine, the executed script is not.
        assert!(refused(&good.0.replace(&sha, &other), &good.1).contains("does not contain"));
        assert!(refused(&good.0.replace("pkgver=1", "pkgver=2"), &good.1).contains("pkgver"));
        assert!(
            refused(&format!("{}curl https://elsewhere\n", good.0), &good.1)
                .contains("which .SRCINFO does not")
        );
        assert!(refused(&format!("{}pkgver=9.9.9\n", good.0), &good.1).contains("pkgver"));
        for extra in ["\tinstall = demo.install\n", "\tepoch = 1\n"] {
            assert!(refused(&good.0, &format!("{}{extra}", good.1)).contains("declares"));
        }
        assert!(
            refused(&good.0, &good.1.replace("owner/demo/rel", "other/demo/rel"))
                .contains("not a release of this project")
        );
        assert!(refused(&good.0, &good.1.replace("demo-bin", "else-bin")).contains("pkgbase"));
        assert!(
            refused(&good.0, &format!("{}\tsource = https://x\n", good.1))
                .contains("no matching sha256sums")
        );
    }

    #[test]
    fn measures_the_source_archive_of_the_tag() {
        let mut project = project();
        project.archives = 1;
        project.source_archive = true;
        let folder = TempDir::new().unwrap();
        let path = |name: &str| folder.path().join(name);
        fs::write(path("source"), "the source").unwrap();
        let run = |project: &Project, archive: Option<&Path>, tag: &str, sha: &str| {
            let url = format!("https://github.com/owner/demo/archive/refs/tags/{tag}.tar.gz");
            let pkgbuild = format!(
                "# Maintainer: owner <https://github.com/owner>\npkgname=demo-bin\npkgver=1.0.0\n\
                 pkgrel=1\nurl=\"https://github.com/owner/demo\"\n\
                 source=(\"$pkgname.tar.gz::{url}\")\nsha256sums=('{sha}')\n"
            );
            let srcinfo = format!(
                "pkgbase = demo-bin\n\tpkgver = 1.0.0\n\tpkgrel = 1\n\
                 \tsource = demo-bin.tar.gz::{url}\n\tsha256sums = {sha}\n\npkgname = demo-bin\n"
            );
            let asset = |name: &str, text: &str| Asset {
                name: name.into(),
                digest: Some(format!("sha256:{:x}", Sha256::digest(text))),
            };
            let release = Release {
                tag_name: "v1.0.0".into(),
                is_draft: false,
                is_prerelease: false,
                assets: vec![
                    asset("PKGBUILD", &pkgbuild),
                    asset("demo.SRCINFO", &srcinfo),
                ],
            };
            fs::write(path("P"), pkgbuild).unwrap();
            fs::write(path("S"), srcinfo).unwrap();
            let (new_p, new_s, absent) = (path("P"), path("S"), path("absent"));
            check(
                project,
                "v1.0.0",
                &release,
                archive,
                &Files {
                    pkgbuild: &new_p,
                    srcinfo: &new_s,
                },
                &Files {
                    pkgbuild: &absent,
                    srcinfo: &absent,
                },
            )
        };
        let source = path("source");
        let archive = Some(source.as_path());
        let sha = format!("{:x}", Sha256::digest("the source"));
        assert!(run(&project, archive, "v1.0.0", &sha).is_ok());
        let refused = |archive, tag: &str, sha: &str| run(&project, archive, tag, sha).unwrap_err();
        assert!(refused(archive, "v1.0.0", &"c".repeat(64)).contains("not the served one"));
        assert!(refused(None, "v1.0.0", &sha).contains("not the served one"));
        assert!(refused(archive, "v0.9.0", &sha).contains("from v0.9.0"));
        assert!(refused(archive, "main", &sha).contains("not a release of this project"));
        project.source_archive = false;
        assert!(
            run(&project, archive, "v1.0.0", &sha)
                .unwrap_err()
                .contains("not a release of this project")
        );
    }

    #[test]
    fn the_checked_in_channel_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("channels/aur.toml");
        let channel = Channel::load(&path).unwrap();
        assert!(channel.project("ugos-cli").is_ok());
        assert!(channel.project("elsewhere").is_err());
        assert_eq!(
            channel.project("devknx-bin").unwrap().pkgbuild,
            "devknx-bin.PKGBUILD"
        );
    }

    #[test]
    fn two_packages_of_one_repository_need_two_files() {
        let folder = TempDir::new().unwrap();
        let path = folder.path().join("aur.toml");
        let load = |second: &str| {
            let entry = |name: &str, pkgbuild: &str| {
                format!(
                    "[[projects]]\nname = \"{name}\"\nsource_repo = \"owner/demo\"\n\
                     release_workflow = \".github/workflows/release.yml\"\nbuilt_from = \"tag\"\n\
                     tag_prefix = \"v\"\npackage = \"{name}\"\narchives = 1\n\
                     pkgbuild = \"{pkgbuild}\"\n"
                )
            };
            fs::write(
                &path,
                entry("demo", "demo.PKGBUILD") + &entry("demo-bin", second),
            )
            .unwrap();
            Channel::load(&path)
        };
        assert!(load("demo-bin.PKGBUILD").is_ok());
        assert!(load("demo.PKGBUILD").unwrap_err().contains("twice"));
        for bad in ["../PKGBUILD", "*.PKGBUILD", "demo.install"] {
            assert!(load(bad).unwrap_err().contains("malformed"), "{bad}");
        }
    }
}
