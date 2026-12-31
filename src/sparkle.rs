//! Checks a macOS app archive against its release, the app's own Sparkle key and
//! the public feed, and renders the feed. Nothing here writes to the site.

use crate::{
    channel::{
        Action, NAME, PREFIX, REPOSITORY, Release, Source, Steps, Target, VERSION, WORKFLOW, order,
        pattern, read_text,
    },
    manifest::Result,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path, sync::LazyLock};

const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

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
    pub app: String,
    pub bundle_id: String,
    pub public_key: String,
    pub hardware: Option<String>,
    /// The address the installed apps ask, if it is an older one that redirects
    /// to the feed of this site.
    pub feed_alias: Option<String>,
}

/// Where installed apps download the archive. A public GitHub release already
/// serves it; only what nobody can download there is copied to the site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Hosting {
    Release,
    Site,
}

impl Hosting {
    fn other(self) -> Self {
        match self {
            Self::Release => Self::Site,
            Self::Site => Self::Release,
        }
    }
}

/// What the app says about itself.
#[derive(Debug, Deserialize)]
pub struct Info {
    #[serde(rename = "CFBundleIdentifier")]
    pub bundle_id: String,
    #[serde(rename = "CFBundleVersion")]
    pub build: String,
    #[serde(rename = "CFBundleShortVersionString")]
    pub version: String,
    #[serde(rename = "LSMinimumSystemVersion")]
    pub minimum_system: String,
    #[serde(rename = "SUPublicEDKey")]
    pub public_key: String,
    #[serde(rename = "SUFeedURL")]
    pub feed_url: String,
}

#[derive(Debug, Serialize)]
pub struct Verdict {
    pub project: String,
    pub tag: String,
    pub version: String,
    pub build: String,
    pub archive: String,
    pub archive_url: String,
    pub sha256: String,
    pub feed_sha256: String,
    /// The address the app asks for updates.
    pub feed_address: String,
    pub feed_version: Option<String>,
    pub action: Action,
}

pub struct Files<'a> {
    pub archive: &'a Path,
    pub signature: &'a Path,
    /// Info.plist taken out of the archive.
    pub info: &'a Path,
    /// The feed the site serves today; missing before the first publication.
    pub current_feed: &'a Path,
}

static BASE_URL: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^https://[a-z0-9-]+(?:\.[a-z0-9-]+)+$"));
static BUCKET: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$"));
static ACCOUNT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9a-f]{32}$"));
static ARCHIVE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^[A-Za-z0-9][A-Za-z0-9._-]*\{(?:tag|version)\}[A-Za-z0-9._-]*\.(?:zip|dmg)$")
});
static APP: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^[A-Za-z0-9](?:[A-Za-z0-9 _-]*[A-Za-z0-9_-])?\.app$"));
static FEED_ALIAS: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^https://[a-z0-9-]+(?:\.[a-z0-9-]+)+(?:/[A-Za-z0-9_-]+)*/[A-Za-z0-9_-]+\.xml$")
});
static BUNDLE_ID: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+$"));
static HARDWARE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^arm64$"));
static NUMBERS: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9]{1,9}(?:\.[0-9]{1,9}){0,2}$"));
static FEED_BUILD: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"<sparkle:version>([^<]*)</sparkle:version>"));
static FEED_VERSION: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"<sparkle:shortVersionString>([^<]*)</sparkle:shortVersionString>"));

impl Channel {
    pub fn load(path: &Path) -> Result<Self> {
        let channel: Self = toml::from_str(&read_text(path, "AR260")?)
            .map_err(|error| format!("AR260 cannot parse {}: {error}", path.display()))?;
        channel.validate()?;
        Ok(channel)
    }

    fn validate(&self) -> Result<()> {
        if !BASE_URL.is_match(&self.site.base_url)
            || !BUCKET.is_match(&self.site.bucket)
            || !ACCOUNT.is_match(&self.site.account_id)
        {
            return Err("AR260 the site has a malformed field".into());
        }
        if self.projects.is_empty() {
            return Err("AR260 no project declared".into());
        }
        let mut names = BTreeSet::new();
        for project in &self.projects {
            if !NAME.is_match(&project.name)
                || !REPOSITORY.is_match(&project.source_repo)
                || !WORKFLOW.is_match(&project.release_workflow)
                || !PREFIX.is_match(&project.tag_prefix)
                || !ARCHIVE.is_match(&project.archive)
                || !APP.is_match(&project.app)
                || !BUNDLE_ID.is_match(&project.bundle_id)
                || project
                    .hardware
                    .as_ref()
                    .is_some_and(|value| !HARDWARE.is_match(value))
                || project
                    .feed_alias
                    .as_ref()
                    .is_some_and(|address| !FEED_ALIAS.is_match(address))
            {
                return Err(format!(
                    "AR260 project {:?} has a malformed field",
                    project.name
                ));
            }
            project.key()?;
            if !names.insert(&project.name) {
                return Err(format!(
                    "AR260 project {:?} is declared twice",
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
            .ok_or_else(|| format!("AR260 project {name:?} is not declared"))
    }

    pub fn target<'a>(&self, project: &'a Project) -> Target<'a> {
        Target {
            channel: "sparkle",
            domain: self.feed_url(project),
            source_repo: &project.source_repo,
            steps: Steps {
                preparing: &["change", "preflight"],
                writing: &["archive", "feed", "verify"],
            },
        }
    }

    pub fn feed_url(&self, project: &Project) -> String {
        format!("{}/{}/appcast.xml", self.site.base_url, project.name)
    }

    /// The address the installed apps ask.
    fn feed_address(&self, project: &Project) -> String {
        project
            .feed_alias
            .clone()
            .unwrap_or_else(|| self.feed_url(project))
    }

    fn archive_url(&self, project: &Project, tag: &str, hosting: Hosting) -> String {
        let archive = project.archive_name(tag);
        match hosting {
            Hosting::Release => format!(
                "https://github.com/{}/releases/download/{tag}/{archive}",
                project.source_repo
            ),
            Hosting::Site => format!("{}/{}/{archive}", self.site.base_url, project.name),
        }
    }
}

impl Project {
    pub fn version<'a>(&self, tag: &'a str) -> Result<&'a str> {
        tag.strip_prefix(self.tag_prefix.as_str())
            .filter(|version| VERSION.is_match(version))
            .ok_or_else(|| {
                format!(
                    "AR261 tag {tag:?} is not {}<major>.<minor>.<patch>",
                    self.tag_prefix
                )
            })
    }

    pub fn archive_name(&self, tag: &str) -> String {
        let version = tag.strip_prefix(self.tag_prefix.as_str()).unwrap_or(tag);
        self.archive
            .replace("{tag}", tag)
            .replace("{version}", version)
    }

    fn key(&self) -> Result<VerifyingKey> {
        let malformed = || format!("AR260 the public key of {:?} is malformed", self.name);
        let bytes: [u8; 32] = STANDARD
            .decode(&self.public_key)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(malformed)?;
        VerifyingKey::from_bytes(&bytes).map_err(|_| malformed())
    }

    fn validate_app(&self, info: &Info, version: &str, feed_url: &str) -> Result<()> {
        for (field, found, expected) in [
            (
                "CFBundleIdentifier",
                &info.bundle_id,
                self.bundle_id.as_str(),
            ),
            ("CFBundleShortVersionString", &info.version, version),
            ("SUPublicEDKey", &info.public_key, self.public_key.as_str()),
            ("SUFeedURL", &info.feed_url, feed_url),
        ] {
            if found != expected {
                return Err(format!(
                    "AR262 {field} of the app is {found:?}, expected {expected:?}"
                ));
            }
        }
        for (field, value) in [
            ("CFBundleVersion", &info.build),
            ("LSMinimumSystemVersion", &info.minimum_system),
        ] {
            if !NUMBERS.is_match(value) {
                return Err(format!("AR262 {field} of the app is malformed: {value:?}"));
            }
        }
        Ok(())
    }
}

/// Compares the released app with its release and with what the site serves.
/// Returns the verdict and the feed that announces exactly this version.
pub fn check(
    channel: &Channel,
    project: &Project,
    tag: &str,
    hosting: Hosting,
    release: &Release,
    files: &Files<'_>,
) -> Result<(Verdict, String)> {
    let version = project.version(tag)?;
    let digests = release.digests(tag)?;
    let name = project.archive_name(tag);

    let size = fs::symlink_metadata(files.archive)
        .map_err(|error| format!("AR262 cannot inspect {name}: {error}"))?;
    if !size.file_type().is_file() || size.len() == 0 || size.len() > MAX_ARCHIVE_BYTES {
        return Err(format!("AR262 {name} is not a file of acceptable size"));
    }
    let archive =
        fs::read(files.archive).map_err(|error| format!("AR262 cannot read {name}: {error}"))?;
    let sha256 = format!("{:x}", Sha256::digest(&archive));
    if digests.get(name.as_str()) != Some(&sha256.as_str()) {
        return Err(format!("AR262 {name} differs from the release asset"));
    }

    // Exactly the test every installed app makes before it accepts an update.
    let encoded = read_text(files.signature, "AR262")?.trim().to_string();
    let signature = STANDARD
        .decode(&encoded)
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .ok_or_else(|| format!("AR262 the signature of {name} is malformed"))?;
    project
        .key()?
        .verify_strict(&archive, &signature)
        .map_err(|_| {
            format!(
                "AR262 {name} is not signed with the key of {}",
                project.name
            )
        })?;

    let info: Info = plist::from_file(files.info)
        .map_err(|error| format!("AR262 cannot read the Info.plist of {name}: {error}"))?;
    project.validate_app(&info, version, &channel.feed_address(project))?;

    let feed_with = |hosting| {
        let url = channel.archive_url(project, tag, hosting);
        render(channel, project, tag, &info, &encoded, archive.len(), &url)
    };
    let feed = feed_with(hosting);
    let elsewhere = feed_with(hosting.other());
    let (action, feed_version) =
        compare(&feed, &elsewhere, version, &info.build, files.current_feed)?;
    let verdict = Verdict {
        project: project.name.clone(),
        tag: tag.to_string(),
        version: version.to_string(),
        build: info.build,
        archive: name,
        archive_url: channel.archive_url(project, tag, hosting),
        sha256,
        feed_sha256: format!("{:x}", Sha256::digest(&feed)),
        feed_address: channel.feed_address(project),
        feed_version,
        action,
    };
    Ok((verdict, feed))
}

/// `elsewhere` is the same feed with the archive at the other place.
fn compare(
    feed: &str,
    elsewhere: &str,
    version: &str,
    build: &str,
    current: &Path,
) -> Result<(Action, Option<String>)> {
    if fs::symlink_metadata(current).is_err() {
        return Ok((Action::Create, None));
    }
    let current = read_text(current, "AR263")?;
    let only = |field: &Regex, shape: &Regex| {
        let mut found = field.captures_iter(&current).map(|hit| hit[1].to_string());
        match (found.next(), found.next()) {
            (Some(value), None) if shape.is_match(&value) => Ok(value),
            _ => Err("AR263 the public feed was not written by this repository".to_string()),
        }
    };
    let current_version = only(&FEED_VERSION, &VERSION)?;
    let current_build = only(&FEED_BUILD, &NUMBERS)?;
    if current == feed {
        return Ok((Action::Unchanged, Some(current_version)));
    }
    if current == elsewhere {
        return Ok((Action::Update, Some(current_version)));
    }
    if current_version == version {
        return Err(format!("AR263 the site serves a different {version}"));
    }
    // Sparkle offers an update only if the build number is higher.
    if order(version) < order(&current_version) || order(build) <= order(&current_build) {
        return Err(format!(
            "AR263 {version} ({build}) does not follow {current_version} ({current_build})"
        ));
    }
    Ok((Action::Update, Some(current_version)))
}

/// Every value has passed a pattern without XML metacharacters.
fn render(
    channel: &Channel,
    project: &Project,
    tag: &str,
    info: &Info,
    signature: &str,
    length: usize,
    archive_url: &str,
) -> String {
    let hardware = project.hardware.as_ref().map_or(String::new(), |value| {
        format!("\n      <sparkle:hardwareRequirements>{value}</sparkle:hardwareRequirements>")
    });
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>{name} updates</title>
    <link>{feed_url}</link>
    <item>
      <title>Version {version}</title>
      <link>https://github.com/{repo}/releases/tag/{tag}</link>
      <sparkle:version>{build}</sparkle:version>
      <sparkle:shortVersionString>{version}</sparkle:shortVersionString>
      <sparkle:minimumSystemVersion>{system}</sparkle:minimumSystemVersion>{hardware}
      <enclosure url="{archive_url}" length="{length}" type="application/octet-stream" sparkle:edSignature="{signature}"/>
    </item>
  </channel>
</rss>
"#,
        name = project.name,
        feed_url = channel.feed_url(project),
        version = info.version,
        repo = project.source_repo,
        build = info.build,
        system = info.minimum_system,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::Asset;
    use ed25519_dalek::{Signer, SigningKey};
    use tempfile::TempDir;

    fn signer(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn channel() -> Channel {
        Channel {
            site: Site {
                base_url: "https://updates.example.org".into(),
                bucket: "updates".into(),
                account_id: "a".repeat(32),
            },
            projects: vec![Project {
                name: "demo".into(),
                source_repo: "owner/demo".into(),
                release_workflow: ".github/workflows/release.yml".into(),
                built_from: Source::Tag,
                tag_prefix: "v".into(),
                archive: "demo-{tag}.app.zip".into(),
                app: "Demo.app".into(),
                bundle_id: "org.example.demo".into(),
                public_key: STANDARD.encode(signer(1).verifying_key().to_bytes()),
                hardware: Some("arm64".into()),
                feed_alias: None,
            }],
        }
    }

    /// One release as it should be; each test spoils a single thing.
    struct Case {
        version: &'static str,
        build: &'static str,
        seed: u8,
        archive: &'static [u8],
        signed: &'static [u8],
        released: &'static [u8],
        bundle_id: &'static str,
        feed_url: &'static str,
        alias: Option<&'static str>,
        current: Option<String>,
        hosting: Hosting,
    }

    impl Case {
        fn new(version: &'static str, build: &'static str) -> Self {
            Self {
                version,
                build,
                seed: 1,
                archive: b"app",
                signed: b"app",
                released: b"app",
                bundle_id: "org.example.demo",
                feed_url: "https://updates.example.org/demo/appcast.xml",
                alias: None,
                current: None,
                hosting: Hosting::Release,
            }
        }

        fn after(mut self, feed: &str) -> Self {
            self.current = Some(feed.into());
            self
        }

        fn on_the_site(mut self) -> Self {
            self.hosting = Hosting::Site;
            self
        }

        fn run(&self) -> Result<(Verdict, String)> {
            let room = TempDir::new().unwrap();
            let path = |name: &str| room.path().join(name);
            fs::write(path("app.zip"), self.archive).unwrap();
            let signature = STANDARD.encode(signer(self.seed).sign(self.signed).to_bytes());
            fs::write(path("edsig"), format!("{signature}\n")).unwrap();
            let mut channel = channel();
            channel.projects[0].feed_alias = self.alias.map(Into::into);
            let project = &channel.projects[0];
            let entries = [
                ("CFBundleIdentifier", self.bundle_id),
                ("CFBundleVersion", self.build),
                ("CFBundleShortVersionString", self.version),
                ("LSMinimumSystemVersion", "12.0"),
                ("SUPublicEDKey", project.public_key.as_str()),
                ("SUFeedURL", self.feed_url),
            ];
            let info: plist::Dictionary = entries
                .into_iter()
                .map(|(key, value)| (key.to_string(), plist::Value::from(value)))
                .collect();
            plist::Value::Dictionary(info)
                .to_file_binary(path("Info.plist"))
                .unwrap();
            if let Some(feed) = &self.current {
                fs::write(path("current.xml"), feed).unwrap();
            }
            let tag = format!("v{}", self.version);
            let release = Release {
                tag_name: tag.clone(),
                is_draft: false,
                is_prerelease: false,
                assets: vec![Asset {
                    name: project.archive_name(&tag),
                    digest: Some(format!("sha256:{:x}", Sha256::digest(self.released))),
                }],
            };
            check(
                &channel,
                project,
                &tag,
                self.hosting,
                &release,
                &Files {
                    archive: &path("app.zip"),
                    signature: &path("edsig"),
                    info: &path("Info.plist"),
                    current_feed: &path("current.xml"),
                },
            )
        }

        fn refused(&self, reason: &str) {
            let error = self.run().unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn tells_create_update_and_unchanged_apart() {
        let (first, feed) = Case::new("1.9.0", "1.9.0").run().unwrap();
        assert_eq!(first.action, Action::Create);
        let again = Case::new("1.9.0", "1.9.0").after(&feed).run().unwrap().0;
        assert_eq!(again.action, Action::Unchanged);
        let next = Case::new("1.10.0", "1.10.0").after(&feed).run().unwrap().0;
        assert_eq!(next.action, Action::Update);
        assert_eq!(next.feed_version.as_deref(), Some("1.9.0"));
    }

    #[test]
    fn announces_the_release_asset_unless_the_site_must_serve_it() {
        const RELEASE: &str =
            "https://github.com/owner/demo/releases/download/v1.0.0/demo-v1.0.0.app.zip";
        const SITE: &str = "https://updates.example.org/demo/demo-v1.0.0.app.zip";
        let (public, public_feed) = Case::new("1.0.0", "1").run().unwrap();
        assert_eq!(public.archive_url, RELEASE);
        assert!(public_feed.contains(&format!(r#"url="{RELEASE}" length="3""#)));
        let (private, private_feed) = Case::new("1.0.0", "1").on_the_site().run().unwrap();
        assert_eq!(private.archive_url, SITE);
        assert!(private_feed.contains(&format!(r#"url="{SITE}" length="3""#)));

        // The same version may move, in both directions, but nothing else.
        for (case, feed) in [
            (Case::new("1.0.0", "1"), &private_feed),
            (Case::new("1.0.0", "1").on_the_site(), &public_feed),
        ] {
            assert_eq!(case.after(feed).run().unwrap().0.action, Action::Update);
        }
        Case::new("1.0.0", "2")
            .after(&private_feed)
            .refused("different 1.0.0");
        let foreign = private_feed.replace("updates.example.org/demo/demo", "example.net/demo");
        Case::new("1.0.0", "1")
            .after(&foreign)
            .refused("different 1.0.0");
    }

    #[test]
    fn refuses_what_an_installed_app_would_not_accept() {
        let mut other_key = Case::new("1.0.0", "1");
        other_key.seed = 2;
        other_key.refused("not signed with the key");
        let mut other_bytes = Case::new("1.0.0", "1");
        other_bytes.signed = b"other";
        other_bytes.refused("not signed with the key");
        let mut foreign_app = Case::new("1.0.0", "1");
        foreign_app.bundle_id = "org.example.other";
        foreign_app.refused("CFBundleIdentifier");
        let mut other_feed = Case::new("1.0.0", "1");
        other_feed.feed_url = "https://demo.example.org/appcast.xml";
        other_feed.refused("SUFeedURL");
        Case::new("1.0.0", "1<2").refused("CFBundleVersion");
    }

    #[test]
    fn an_app_may_ask_an_older_address() {
        const OLD: &str = "https://updates.example.net/helper/appcast.xml";
        let mut case = Case::new("1.0.0", "1");
        case.feed_url = OLD;
        case.refused("SUFeedURL");
        case.alias = Some(OLD);
        let (verdict, feed) = case.run().unwrap();
        assert_eq!(verdict.feed_address, OLD);
        // The feed itself names the place it really lives at.
        assert!(feed.contains("<link>https://updates.example.org/demo/appcast.xml</link>"));
        // A new app must not ask an address nobody redirects.
        case.feed_url = "https://updates.example.org/demo/appcast.xml";
        case.refused("SUFeedURL");
        let mut channel = channel();
        for alias in [
            "http://example.net/appcast.xml",
            "https://example.net/a b.xml",
        ] {
            channel.projects[0].feed_alias = Some(alias.into());
            assert!(channel.validate().is_err(), "{alias}");
        }
    }

    #[test]
    fn an_archive_is_named_after_tag_or_version() {
        let mut channel = channel();
        for (archive, name) in [
            ("Demo-{version}.dmg", Some("Demo-1.2.0.dmg")),
            ("demo-{tag}.app.zip", Some("demo-v1.2.0.app.zip")),
            ("Demo.dmg", None),
            ("Demo-{version}.pkg", None),
        ] {
            channel.projects[0].archive = archive.into();
            assert_eq!(channel.validate().is_ok(), name.is_some(), "{archive}");
            if let Some(name) = name {
                assert_eq!(channel.projects[0].archive_name("v1.2.0"), name);
            }
        }
        channel.projects[0].archive = "demo-{tag}.zip".into();
        channel.projects[0].app = "Demo Server.app".into();
        assert!(channel.validate().is_ok());
        channel.projects[0].app = "../Demo.app".into();
        assert!(channel.validate().is_err());
    }

    #[test]
    fn refuses_bytes_other_than_the_released_ones() {
        let mut case = Case::new("1.0.0", "1");
        case.released = b"other";
        case.refused("differs from the release asset");
    }

    #[test]
    fn refuses_a_step_back_and_a_changed_release() {
        let feed = Case::new("1.1.0", "11").run().unwrap().1;
        Case::new("1.0.9", "12")
            .after(&feed)
            .refused("does not follow");
        Case::new("1.2.0", "11")
            .after(&feed)
            .refused("does not follow");
        Case::new("1.1.0", "12")
            .after(&feed)
            .refused("different 1.1.0");
        Case::new("1.2.0", "12")
            .after("<rss/>")
            .refused("not written by");
        let twice = format!("{feed}{feed}");
        Case::new("1.2.0", "12")
            .after(&twice)
            .refused("not written by");
    }

    #[test]
    fn the_checked_in_channel_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("channels/sparkle.toml");
        let channel = Channel::load(&path).unwrap();
        assert!(channel.project("devknx").is_ok());
        let mut broken = channel;
        broken.projects[0].public_key = "AAAA".into();
        assert!(broken.validate().is_err());
    }
}
