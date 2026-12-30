//! Checks the crates of a release against the public Cargo registry and
//! extends its index. The index only grows: a published version never changes.

use crate::{
    channel::{
        Action, NAME, PREFIX, REPOSITORY, Release, Source, Steps, Target, VERSION, WORKFLOW, order,
        pattern, read_text,
    },
    manifest::Result,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::LazyLock,
};

const CRATES_IO: &str = "https://github.com/rust-lang/crates.io-index";
const MAX_CRATE_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub site: Site,
    pub projects: Vec<Project>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Site {
    pub base_url: String,
    pub bucket: String,
    pub account_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    pub source_repo: String,
    pub release_workflow: String,
    pub built_from: Source,
    pub tag_prefix: String,
    pub archive: String,
    /// The project owns the crate of this name and all named `<namespace>-*`.
    pub namespace: String,
}

/// One line of a sparse index, as far as it is judged here.
#[derive(Deserialize)]
struct Line {
    name: String,
    vers: String,
    cksum: String,
    yanked: bool,
    deps: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    package: Option<String>,
    /// Missing for a crate of this registry.
    registry: Option<String>,
}

impl Dependency {
    fn target(&self) -> &str {
        self.package.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Debug, Serialize)]
pub struct Verdict {
    pub project: String,
    pub tag: String,
    pub version: String,
    /// Dependencies first, so that the index never leads to a missing crate.
    pub crates: Vec<Crate>,
    pub page: Page,
    pub action: Action,
}

/// The registry's landing page.
#[derive(Debug, Serialize)]
pub struct Page {
    /// Digest of the public page, empty if there is none.
    pub base: String,
    pub sha256: String,
}

#[derive(Debug, Serialize)]
pub struct Crate {
    pub name: String,
    pub sha256: String,
    pub index_path: String,
    /// Digest of the public index file, empty if there is none.
    pub index_base: String,
    pub index_sha256: String,
    pub action: Action,
}

static BASE_URL: LazyLock<Regex> = LazyLock::new(|| pattern(r"^https://[a-z0-9.-]+$"));
static BUCKET: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$"));
static ACCOUNT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9a-f]{32}$"));
static ARCHIVE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^[A-Za-z0-9][A-Za-z0-9._-]*\{version\}[A-Za-z0-9._-]*\.tar$"));

impl Channel {
    pub fn load(path: &Path) -> Result<Self> {
        let channel: Self = toml::from_str(&read_text(path, "AR320")?)
            .map_err(|error| format!("AR320 cannot parse {}: {error}", path.display()))?;
        let site = &channel.site;
        if !BASE_URL.is_match(&site.base_url)
            || !BUCKET.is_match(&site.bucket)
            || !ACCOUNT.is_match(&site.account_id)
        {
            return Err("AR320 the site has a malformed field".into());
        }
        let mut names = BTreeSet::new();
        for project in &channel.projects {
            if !NAME.is_match(&project.name)
                || !REPOSITORY.is_match(&project.source_repo)
                || !WORKFLOW.is_match(&project.release_workflow)
                || !PREFIX.is_match(&project.tag_prefix)
                || !ARCHIVE.is_match(&project.archive)
                || !NAME.is_match(&project.namespace)
            {
                return Err(format!(
                    "AR320 project {:?} has a malformed field",
                    project.name
                ));
            }
            if !names.insert(&project.name) {
                return Err(format!(
                    "AR320 project {:?} is declared twice",
                    project.name
                ));
            }
            // A crate belongs to one project, so none can publish another's.
            if channel
                .projects
                .iter()
                .any(|other| other.name != project.name && other.owns(&project.namespace))
            {
                return Err(format!(
                    "AR320 the namespace of {:?} lies in another project's",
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
            .ok_or_else(|| format!("AR320 project {name:?} is not declared"))
    }

    pub fn target<'a>(&self, project: &'a Project) -> Target<'a> {
        Target {
            channel: "registry",
            domain: self.site.base_url.trim_start_matches("https://").into(),
            source_repo: &project.source_repo,
            steps: Steps {
                preparing: &["change", "preflight"],
                writing: &["crates", "index", "verify"],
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
                    "AR321 tag {tag:?} is not {}<major>.<minor>.<patch>",
                    self.tag_prefix
                )
            })
    }

    fn owns(&self, name: &str) -> bool {
        name.strip_prefix(self.namespace.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    }

    /// The crates `index.jsonl` names, checked before a name becomes a path.
    pub fn crates(&self, index: &Path) -> Result<Vec<String>> {
        let text = read_text(index, "AR322")?;
        let names = self.lines(&text)?.into_keys().collect();
        Ok(names)
    }

    fn lines<'a>(&self, text: &'a str) -> Result<BTreeMap<String, (&'a str, Line)>> {
        let mut lines = BTreeMap::new();
        for text in text.lines() {
            let line = parse(text)?;
            if !NAME.is_match(&line.name) || !self.owns(&line.name) {
                return Err(format!(
                    "AR322 {:?} is outside the namespace {}",
                    line.name, self.namespace
                ));
            }
            if lines.insert(line.name.clone(), (text, line)).is_some() {
                return Err("AR322 index.jsonl names a crate twice".into());
            }
        }
        if lines.is_empty() {
            return Err("AR322 index.jsonl names no crate".into());
        }
        Ok(lines)
    }

    pub fn archive_name(&self, version: &str) -> String {
        self.archive.replace("{version}", version)
    }
}

/// Where the sparse protocol looks for a crate. Names have two letters or more.
pub fn index_path(name: &str) -> String {
    match name.len() {
        2 => format!("2/{name}"),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    }
}

/// `released` holds the members of the archive, `served` the public
/// `<crate>.index`, `<crate>.crate` and `index.html` where they exist. The new index of every
/// crate is written to `output` as `<crate>.index`.
pub fn check(
    project: &Project,
    tag: &str,
    release: &Release,
    released: &Path,
    served: &Path,
    output: &Path,
) -> Result<Verdict> {
    let version = project.version(tag)?;
    if !release
        .digests(tag)?
        .contains_key(project.archive_name(version).as_str())
    {
        return Err(format!(
            "AR322 release {tag} carries no {}",
            project.archive_name(version)
        ));
    }
    let text = read_text(&released.join("index.jsonl"), "AR322")?;
    let mut lines = project.lines(&text)?;
    let known: BTreeSet<String> = lines.keys().cloned().collect();
    let mut crates: Vec<Crate> = Vec::new();
    while !lines.is_empty() {
        let next = lines
            .iter()
            .find(|(name, (_, line))| {
                line.deps.iter().all(|dependency| {
                    let target = dependency.target();
                    target == name.as_str() || !lines.contains_key(target)
                })
            })
            .map(|(name, _)| name.clone())
            .ok_or("AR323 the released crates depend on each other in a circle")?;
        let (text, line) = lines.remove(&next).ok_or("AR323 a crate disappeared")?;
        crates.push(one(
            &next, version, text, &line, &known, released, served, output,
        )?);
    }
    let public = served.join("index.html");
    let page = Page {
        base: if public.exists() {
            digest_of(&public)?
        } else {
            String::new()
        },
        sha256: digest_of(&released.join("index.html"))?,
    };
    let action = if page.base == page.sha256
        && crates.iter().all(|found| found.action == Action::Unchanged)
    {
        Action::Unchanged
    } else if crates.iter().all(|found| found.index_base.is_empty()) {
        Action::Create
    } else {
        Action::Update
    };
    Ok(Verdict {
        project: project.name.clone(),
        tag: tag.into(),
        version: version.into(),
        crates,
        page,
        action,
    })
}

#[allow(clippy::too_many_arguments)]
fn one(
    name: &str,
    version: &str,
    text: &str,
    line: &Line,
    known: &BTreeSet<String>,
    released: &Path,
    served: &Path,
    output: &Path,
) -> Result<Crate> {
    let sha256 = digest_of(&released.join(format!("{name}-{version}.crate")))?;
    if line.vers != version || line.cksum != sha256 || line.yanked {
        return Err(format!(
            "AR323 the index line of {name} does not describe its released archive"
        ));
    }
    for dependency in &line.deps {
        let target = dependency.target();
        let resolvable = match &dependency.registry {
            None => known.contains(target),
            Some(registry) => registry == CRATES_IO,
        };
        if !resolvable {
            return Err(format!(
                "AR323 {name} depends on {target}, which is neither in this release nor on crates.io"
            ));
        }
    }

    let index = served.join(format!("{name}.index"));
    let current = if index.exists() {
        read_text(&index, "AR324")?
    } else {
        String::new()
    };
    if !current.is_empty() && !current.ends_with('\n') {
        return Err(format!("AR324 the public index of {name} is cut off"));
    }
    let mut announced = false;
    for old in current.lines() {
        let found = parse(old)?;
        if found.name != name {
            return Err(format!("AR324 the public index of {name} names another"));
        }
        if found.vers == version {
            if value(old)? != value(text)? {
                return Err(format!(
                    "AR324 {name} {version} is already published with other content"
                ));
            }
            announced = true;
        } else if !VERSION.is_match(&found.vers) || order(&found.vers) > order(version) {
            return Err(format!(
                "AR324 {name} is already at {}, not below {version}",
                found.vers
            ));
        }
    }
    let archive = served.join(format!("{name}.crate"));
    let stored = archive.exists();
    if stored && digest_of(&archive)? != sha256 {
        return Err(format!(
            "AR324 the archive of {name} {version} is already published with other content"
        ));
    }
    let next = if announced {
        current.clone()
    } else {
        format!("{current}{text}\n")
    };
    let path = output.join(format!("{name}.index"));
    fs::write(&path, &next)
        .map_err(|error| format!("AR324 cannot write {}: {error}", path.display()))?;
    Ok(Crate {
        name: name.into(),
        sha256,
        index_path: index_path(name),
        index_base: if current.is_empty() {
            String::new()
        } else {
            hex(current.as_bytes())
        },
        index_sha256: hex(next.as_bytes()),
        action: match (announced && stored, current.is_empty()) {
            (true, _) => Action::Unchanged,
            (false, true) => Action::Create,
            (false, false) => Action::Update,
        },
    })
}

fn parse(text: &str) -> Result<Line> {
    serde_json::from_str(text).map_err(|error| format!("AR322 cannot read an index line: {error}"))
}

fn value(text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|error| format!("AR322 cannot read an index line: {error}"))
}

fn digest_of(path: &Path) -> Result<String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("AR322 cannot inspect {}: {error}", path.display()))?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_CRATE_BYTES {
        return Err(format!(
            "AR322 {} is not a regular file of acceptable size",
            path.display()
        ));
    }
    fs::read(path)
        .map(|bytes| hex(&bytes))
        .map_err(|error| format!("AR322 cannot read {}: {error}", path.display()))
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    struct Case {
        released: TempDir,
        served: TempDir,
        output: TempDir,
    }

    fn channel() -> Channel {
        toml::from_str(
            r#"
            [site]
            base_url = "https://crates.example.org"
            bucket = "crates"
            account_id = "00000000000000000000000000000000"
            [[projects]]
            name = "demo"
            source_repo = "owner/demo"
            release_workflow = ".github/workflows/release.yml"
            built_from = "tag"
            tag_prefix = "v"
            archive = "demo-{version}-crates.tar"
            namespace = "demo"
            "#,
        )
        .unwrap()
    }

    fn line(name: &str, version: &str, bytes: &[u8], deps: Value) -> Value {
        json!({"name": name, "vers": version, "cksum": hex(bytes), "yanked": false,
               "deps": deps, "features": {}, "v": 1})
    }

    fn own(name: &str) -> Value {
        json!([{"name": name, "registry": null, "package": null, "req": "^1"}])
    }

    impl Case {
        fn new() -> Self {
            let case = Self {
                released: TempDir::new().unwrap(),
                served: TempDir::new().unwrap(),
                output: TempDir::new().unwrap(),
            };
            fs::write(case.released.path().join("demo-sys-1.1.0.crate"), "sys").unwrap();
            fs::write(case.released.path().join("demo-1.1.0.crate"), "demo").unwrap();
            fs::write(case.released.path().join("index.html"), "page").unwrap();
            case.lines(&[
                line("demo-sys", "1.1.0", b"sys", json!([])),
                line("demo", "1.1.0", b"demo", own("demo-sys")),
            ]);
            case
        }

        fn lines(&self, lines: &[Value]) {
            let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
            fs::write(self.released.path().join("index.jsonl"), text).unwrap();
        }

        fn serve(&self, file: &str, text: &str) {
            fs::write(self.served.path().join(file), text).unwrap();
        }

        fn judge(&self) -> Result<Verdict> {
            let channel = channel();
            let release = serde_json::from_value(json!({
                "tagName": "v1.1.0", "isDraft": false, "isPrerelease": false,
                "assets": [{"name": "demo-1.1.0-crates.tar", "digest": "sha256:00"}]
            }))
            .unwrap();
            check(
                channel.project("demo")?,
                "v1.1.0",
                &release,
                self.released.path(),
                self.served.path(),
                self.output.path(),
            )
        }

        fn refused(&self, message: &str) {
            let error = self.judge().unwrap_err();
            assert!(error.contains(message), "{message}: {error}");
        }
    }

    #[test]
    fn the_index_only_grows() {
        let case = Case::new();
        assert_eq!(case.judge().unwrap().action, Action::Create);

        let old = format!("{}\n", line("demo", "1.0.0", b"old", json!([])));
        case.serve("demo.index", &old);
        let verdict = case.judge().unwrap();
        assert_eq!(verdict.action, Action::Update);
        assert_eq!(verdict.crates[0].name, "demo-sys");
        assert_eq!(verdict.crates[1].index_base, hex(old.as_bytes()));
        let next = fs::read_to_string(case.output.path().join("demo.index")).unwrap();
        assert!(next.starts_with(&old));
        assert_eq!(next.lines().count(), 2);

        // Half a publication is completed, a whole one changes nothing.
        let sys = fs::read_to_string(case.output.path().join("demo-sys.index")).unwrap();
        case.serve("demo.index", &next);
        case.serve("demo-sys.index", &sys);
        case.serve("demo.crate", "demo");
        assert_eq!(case.judge().unwrap().action, Action::Update);
        case.serve("demo-sys.crate", "sys");
        assert_eq!(case.judge().unwrap().action, Action::Update);
        case.serve("index.html", "page");
        assert_eq!(case.judge().unwrap().action, Action::Unchanged);
    }

    #[test]
    fn published_content_never_changes() {
        let case = Case::new();
        case.serve("demo.crate", "other");
        case.refused("archive of demo 1.1.0 is already published");

        let case = Case::new();
        let other = line("demo", "1.1.0", b"other", json!([]));
        case.serve("demo.index", &format!("{other}\n"));
        case.refused("already published with other content");

        let case = Case::new();
        let newer = line("demo", "1.2.0", b"newer", json!([]));
        case.serve("demo.index", &format!("{newer}\n"));
        case.refused("already at 1.2.0");
        case.serve("demo.index", &newer.to_string());
        case.refused("cut off");
        case.serve(
            "demo.index",
            &format!("{}\n", line("x1", "1.0.0", b"", json!([]))),
        );
        case.refused("names another");
    }

    #[test]
    fn index_lines_must_describe_the_archives() {
        let sys = line("demo-sys", "1.1.0", b"sys", json!([]));
        let foreign = json!([{"name": "x", "registry": "https://example.net", "package": null}]);
        let cases = [
            (line("demo", "1.1.0", b"other", json!([])), "not describe"),
            (line("demo", "1.0.0", b"demo", json!([])), "not describe"),
            (line("demo", "1.1.0", b"demo", own("serde")), "neither in"),
            (line("demo", "1.1.0", b"demo", foreign), "neither in"),
            (line("evil", "1.1.0", b"demo", json!([])), "outside"),
            (line("demos", "1.1.0", b"demo", json!([])), "outside"),
            (line("demo-../x", "1.1.0", b"demo", json!([])), "outside"),
            (sys.clone(), "twice"),
        ];
        for (second, message) in cases {
            let case = Case::new();
            case.lines(&[sys.clone(), second]);
            case.refused(message);
        }
        let case = Case::new();
        case.lines(&[]);
        case.refused("names no crate");
        case.lines(&[
            line("demo-sys", "1.1.0", b"sys", own("demo")),
            line("demo", "1.1.0", b"demo", own("demo-sys")),
        ]);
        case.refused("in a circle");
        let case = Case::new();
        fs::remove_file(case.released.path().join("index.html")).unwrap();
        case.refused("index.html");
    }

    #[test]
    fn the_manifest_and_the_paths_are_sound() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("channels/registry.toml");
        let channel = Channel::load(&path).unwrap();
        let project = channel.project("ami-rust").unwrap();
        assert_eq!(project.archive_name("0.5.0"), "ami-rust-0.5.0-crates.tar");
        assert!(project.owns("aros") && project.owns("aros-new") && !project.owns("arosx"));
        assert_eq!(index_path("aros-sys"), "ar/os/aros-sys");
        assert_eq!(index_path("abc"), "3/a/abc");
        assert_eq!(index_path("ab"), "2/ab");
    }
}
