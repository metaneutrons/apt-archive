//! Checks a project's AUR package against its release and the AUR. Nothing here
//! writes, and PKGBUILD, which is a shell script, is only ever read as text.

use crate::{
    homebrew::{
        Action, NAME, PREFIX, REPOSITORY, Release, VERSION, WORKFLOW, order, pattern, read_text,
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
}

/// The ref the release workflow ran on. The commit has to be the tagged one
/// either way.
#[derive(Copy, Clone, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Tag,
    Main,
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

static PKGREL: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[1-9][0-9]{0,3}$"));

/// What the AUR shows and installs, according to .SRCINFO.
struct Info {
    version: String,
    pkgrel: u32,
    tag: String,
    archives: BTreeMap<String, String>,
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
        for project in &channel.projects {
            if !NAME.is_match(&project.name)
                || !NAME.is_match(&project.package)
                || !REPOSITORY.is_match(&project.source_repo)
                || !WORKFLOW.is_match(&project.release_workflow)
                || !PREFIX.is_match(&project.tag_prefix)
                || project.archives == 0
            {
                return Err(format!(
                    "AR230 project {:?} has a malformed field",
                    project.name
                ));
            }
            if !names.insert(&project.name) || !packages.insert(&project.package) {
                return Err(format!(
                    "AR230 project {:?} or its package is declared twice",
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
            .filter(|version| VERSION.is_match(version))
            .ok_or_else(|| {
                format!(
                    "AR231 tag {tag:?} is not {}<major>.<minor>.<patch>",
                    self.tag_prefix
                )
            })
    }

    pub fn source_ref(&self, tag: &str) -> String {
        match self.built_from {
            Source::Tag => format!("refs/tags/{tag}"),
            Source::Main => "refs/heads/main".into(),
        }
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
        let version = one("pkgver")?;
        let pkgrel = one("pkgrel")?;
        if !VERSION.is_match(version) || !PKGREL.is_match(pkgrel) {
            return Err("AR232 pkgver or pkgrel is malformed".into());
        }
        // An install script runs as root on the user's machine, and an epoch
        // overrides every version comparison. Neither is expected here.
        for key in ["install", "epoch"] {
            if fields.contains_key(key) {
                return Err(format!("AR232 the package declares {key:?}"));
            }
        }

        let base = format!("https://github.com/{}/releases/download/", self.source_repo);
        let mut tags = BTreeSet::new();
        let mut archives = BTreeMap::new();
        let mut urls = Vec::new();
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
                let (tag, name) = url
                    .strip_prefix(&base)
                    .and_then(|rest| rest.split_once('/'))
                    .filter(|(tag, name)| {
                        !tag.is_empty() && !name.is_empty() && !name.contains(['/', '#', '?'])
                    })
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
            version: version.into(),
            pkgrel: pkgrel.parse().expect("validated pkgrel"),
            tag: tags.pop_first().expect("exactly one tag"),
            archives,
            urls,
        })
    }
}

impl Info {
    fn full_version(&self) -> String {
        format!("{}-{}", self.version, self.pkgrel)
    }

    fn compare(&self, other: &Self) -> Ordering {
        (order(&self.version), self.pkgrel).cmp(&(order(&other.version), other.pkgrel))
    }

    /// .SRCINFO is what the AUR displays, PKGBUILD is what gets executed. Both
    /// have to say the same.
    fn matches(&self, project: &Project, pkgbuild: &str) -> Result<()> {
        for (key, value) in [
            ("pkgname", project.package.clone()),
            ("pkgver", self.version.clone()),
            ("pkgrel", self.pkgrel.to_string()),
        ] {
            let assignment = format!("{key}=");
            let mut found = pkgbuild
                .lines()
                .filter_map(|line| line.trim_start().strip_prefix(assignment.as_str()));
            if found.next() != Some(value.as_str()) || found.next().is_some() {
                return Err(format!("AR232 PKGBUILD does not set {key} once to {value}"));
            }
        }
        for text in self.urls.iter().chain(self.archives.values()) {
            if !pkgbuild.contains(text.as_str()) {
                return Err(format!("AR232 PKGBUILD does not contain {text}"));
            }
        }
        if pkgbuild.matches("://").count() != self.urls.len() + 1 {
            return Err("AR232 PKGBUILD names an address that .SRCINFO does not".into());
        }
        Ok(())
    }
}

/// Compares the released package with its release and with what the AUR has.
pub fn check(
    project: &Project,
    tag: &str,
    release: &Release,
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
        ("PKGBUILD".to_string(), &pkgbuild),
        (format!("{}.SRCINFO", project.name), &srcinfo),
    ] {
        if digests.get(asset.as_str()) != Some(&digest(text).as_str()) {
            return Err(format!("AR232 {asset} differs from the release asset"));
        }
    }
    let info = project.info(&srcinfo)?;
    info.matches(project, &pkgbuild)?;
    if info.version != version || info.tag != tag {
        return Err(format!(
            "AR232 the package of {tag} is {} from {}",
            info.version, info.tag
        ));
    }
    if info.archives.len() != project.archives {
        return Err(format!(
            "AR232 the package names {} archives, expected {}",
            info.archives.len(),
            project.archives
        ));
    }
    for (name, sha) in &info.archives {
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
            let old = project.info(&old_srcinfo)?;
            let same = old_srcinfo == srcinfo && read_text(current.pkgbuild, "AR233")? == pkgbuild;
            let action = match info.compare(&old) {
                _ if same => Action::Unchanged,
                Ordering::Greater => Action::Update,
                Ordering::Equal => {
                    return Err(format!(
                        "AR233 the AUR carries different files for {}",
                        info.full_version()
                    ));
                }
                Ordering::Less => {
                    return Err(format!(
                        "AR233 {} is older than {} in the AUR",
                        info.full_version(),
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
        version: info.full_version(),
        pkgbuild_sha256: digest(&pkgbuild),
        srcinfo_sha256: digest(&srcinfo),
        aur_version,
        action,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::homebrew::Asset;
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
        }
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
            &project(),
            tag,
            &release,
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
                .contains("names an address")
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
    fn the_checked_in_channel_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("channels/aur.toml");
        let channel = Channel::load(&path).unwrap();
        assert!(channel.project("ugos-cli").is_ok());
        assert!(channel.project("elsewhere").is_err());
    }
}
