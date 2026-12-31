use crate::{
    archive, aur, channel, crates_io, handoff, handover, homebrew,
    manifest::{Manifest, Result},
    receipt, registry, release_time, snapshot, sparkle,
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read},
    path::PathBuf,
    sync::OnceLock,
};

#[derive(Parser)]
#[command(
    name = "apt-archive-tool",
    version,
    about = "Rust production tool for the shared APT archives"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Target {
        #[arg(long)]
        manifest: PathBuf,
    },
    Signing {
        #[arg(long)]
        manifest: PathBuf,
    },
    Project {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        project: String,
    },
    ValidateRequest {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        project: Option<String>,
    },
    ValidateRetirement {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        project: String,
    },
    SelectTags {
        #[arg(long)]
        keep: usize,
    },
    SelectAssets {
        #[arg(long, value_delimiter = ',')]
        packages: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        architectures: Vec<String>,
    },
    AssetDigest {
        #[arg(long)]
        name: String,
    },
    HandoffSelect {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        handoff: PathBuf,
        #[arg(long)]
        version: String,
    },
    Render {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        pool_dir: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        publication_epoch: u64,
        #[arg(long)]
        component: Option<String>,
    },
    ReleaseTime {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        release: PathBuf,
        #[arg(long)]
        publication_epoch: u64,
        #[arg(long)]
        now_epoch: Option<u64>,
        #[arg(long)]
        max_age_seconds: Option<u64>,
    },
    Plan {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        archive_dir: PathBuf,
        #[arg(long)]
        publication_epoch: u64,
        #[arg(long, value_enum, default_value_t = OutputFormat::Tsv)]
        format: OutputFormat,
    },
    SnapshotPrepare {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        baseline: PathBuf,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        incoming_pool: Option<PathBuf>,
        #[arg(long)]
        retire_project: Option<String>,
        #[arg(long)]
        output_pool: PathBuf,
    },
    SnapshotGuard {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        baseline: PathBuf,
        #[arg(long)]
        plan: PathBuf,
    },
    SnapshotCommitGuard {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        baseline: PathBuf,
    },
    VerifyCandidate {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        archive_dir: PathBuf,
        #[arg(long)]
        publication_epoch: u64,
    },
    VerifyPublication {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        archive_dir: PathBuf,
        #[arg(long)]
        publication_epoch: u64,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        local_only: bool,
    },
    ReceiptInventory {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        archive_dir: PathBuf,
        #[arg(long)]
        publication_epoch: u64,
        #[arg(long)]
        project: Option<String>,
    },
    Receipt(ReceiptArgs),
    HomebrewProject {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
    },
    /// Reads the release as JSON from stdin and writes nothing but the verdict.
    HomebrewCheck {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
        #[arg(long)]
        formula: PathBuf,
        #[arg(long)]
        tap_formula: PathBuf,
        #[arg(long, requires = "tap_cask")]
        cask: Option<PathBuf>,
        #[arg(long, requires = "cask")]
        tap_cask: Option<PathBuf>,
    },
    HomebrewReceipt(ReleaseReceiptArgs),
    AurReceipt(ReleaseReceiptArgs),
    SparkleReceipt(ReleaseReceiptArgs),
    /// Validates a project and tag, and prints what check-aur.sh needs.
    AurProject {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
    },
    /// Compares a released package with its release (stdin) and the AUR.
    AurCheck {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
        #[arg(long)]
        pkgbuild: PathBuf,
        #[arg(long)]
        srcinfo: PathBuf,
        /// The source archive GitHub serves for the tag, if the project uses it.
        #[arg(long)]
        source_archive: Option<PathBuf>,
        /// Clone of the package's AUR repository.
        #[arg(long)]
        aur: PathBuf,
    },
    /// Validates a project and tag, and prints what check-crates.sh needs.
    CratesProject {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
    },
    /// Compares the served crates with their release (stdin) and its commit.
    CratesCheck {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
        #[arg(long)]
        commit: String,
        /// Directory with the answer of crates.io and the archive of each crate.
        #[arg(long)]
        served: PathBuf,
    },
    /// Records a check of crates.io.
    CratesReceipt(ReleaseReceiptArgs),
    /// Validates a project and tag, and prints what check-registry.sh needs.
    RegistryProject {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
    },
    /// Prints each crate a released index.jsonl names with its index path.
    RegistryCrates {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        index: PathBuf,
    },
    /// Compares released crates with their release (stdin) and the registry.
    RegistryCheck {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
        /// Directory with the members of the released archive.
        #[arg(long)]
        released: PathBuf,
        /// Directory with the public index and archive of each crate, if any.
        #[arg(long)]
        served: PathBuf,
        /// Existing directory that receives the new index of each crate.
        #[arg(long)]
        output: PathBuf,
    },
    RegistryReceipt(ReleaseReceiptArgs),
    /// Validates a project and tag, and prints what check-sparkle.sh needs.
    SparkleProject {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
    },
    /// Checks what a project outside GitHub handed over, and prints the release.
    HandoverCheck {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
        #[arg(long)]
        statement: PathBuf,
        #[arg(long)]
        signature: PathBuf,
    },
    /// Compares a released app with its release (stdin) and the public feed.
    SparkleCheck {
        #[arg(long)]
        channel: PathBuf,
        #[arg(long)]
        project: String,
        #[arg(long)]
        tag: String,
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        signature: PathBuf,
        /// Where installed apps download the archive.
        #[arg(long)]
        hosting: sparkle::Hosting,
        /// Info.plist taken out of the archive.
        #[arg(long)]
        info: PathBuf,
        /// The public feed; the file is missing if there is none yet.
        #[arg(long)]
        current_feed: PathBuf,
        /// Receives the feed that announces this version.
        #[arg(long)]
        feed: PathBuf,
    },
}

#[derive(Args)]
struct ReleaseReceiptArgs {
    #[arg(long)]
    channel: PathBuf,
    #[arg(long)]
    project: String,
    #[arg(long)]
    tag: String,
    #[arg(long)]
    check_result: String,
    #[arg(long)]
    publish_result: String,
    #[arg(long)]
    failed_step: Option<String>,
    /// JSON from the channel's check; empty when the check failed.
    #[arg(long)]
    verdict: Option<String>,
    #[arg(long)]
    pull_request: Option<String>,
    #[command(flatten)]
    run: RunArgs,
}

#[derive(Args)]
struct RunArgs {
    #[arg(long)]
    repository: String,
    #[arg(long)]
    run_id: u64,
    #[arg(long)]
    run_attempt: u64,
    #[arg(long)]
    event: String,
    #[arg(long)]
    actor: String,
    #[arg(long)]
    commit: String,
    #[arg(long)]
    finished_epoch: u64,
}

impl RunArgs {
    fn describe(&self) -> receipt::Run {
        receipt::Run {
            repository: self.repository.clone(),
            id: self.run_id,
            attempt: self.run_attempt,
            event: self.event.clone(),
            actor: self.actor.clone(),
            commit: self.commit.clone(),
            url: format!(
                "https://github.com/{}/actions/runs/{}/attempts/{}",
                self.repository, self.run_id, self.run_attempt
            ),
        }
    }
}

#[derive(Args)]
struct ReceiptArgs {
    #[arg(long)]
    manifest: PathBuf,
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    retire_project: Option<String>,
    #[arg(long)]
    preflight_result: String,
    #[arg(long)]
    publish_result: String,
    #[arg(long)]
    failed_step: Option<String>,
    /// Compact JSON from `receipt-inventory`; empty when the run ended earlier.
    #[arg(long)]
    inventory: Option<String>,
    #[command(flatten)]
    run: RunArgs,
}

#[derive(Copy, Clone, Eq, PartialEq, ValueEnum)]
enum OutputFormat {
    Tsv,
    Json,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseListing {
    #[serde(rename = "tagName")]
    tag_name: String,
    #[serde(rename = "isDraft")]
    is_draft: bool,
    #[serde(rename = "isPrerelease")]
    is_prerelease: bool,
    #[serde(rename = "publishedAt")]
    published_at: Option<String>,
}

#[derive(Deserialize)]
struct AssetRelease {
    #[serde(rename = "tagName")]
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
}

pub fn run() -> Result<()> {
    match Cli::parse().command {
        Commands::Target { manifest } => {
            let manifest = Manifest::load(&manifest)?;
            println!(
                "{}\t{}",
                manifest.publication.r2_bucket, manifest.publication.r2_account_id
            );
        }
        Commands::Signing { manifest } => {
            let manifest = Manifest::load(&manifest)?;
            if manifest.signing.primary_fingerprint == "TBD"
                || manifest.signing.signing_subkey == "TBD"
            {
                return Err("AR130 signing values are still TBD".into());
            }
            println!(
                "{}\t{}\t{}\t{}",
                manifest.signing.primary_fingerprint,
                manifest.signing.signing_subkey,
                manifest.release.suite,
                manifest.domain.keyring_package
            );
        }
        Commands::Project { manifest, project } => {
            let manifest = Manifest::load(&manifest)?;
            let selected = manifest.import_project(&project)?;
            println!(
                "{}\t{}\t{}\t{}",
                selected.source_repo,
                selected.packages.join(","),
                manifest.release.architectures.join(","),
                selected.keep_versions
            );
        }
        Commands::ValidateRequest { manifest, project } => {
            let manifest = Manifest::load(&manifest)?;
            if let Some(project) = project.as_deref().filter(|value| !value.is_empty()) {
                manifest.import_project(project)?;
            }
        }
        Commands::ValidateRetirement { manifest, project } => {
            let manifest = Manifest::load(&manifest)?;
            manifest.retirement(&project)?;
        }
        Commands::SelectTags { keep } => select_tags(keep)?,
        Commands::SelectAssets {
            packages,
            architectures,
        } => select_assets(&packages, &architectures)?,
        Commands::AssetDigest { name } => asset_digest(&name)?,
        Commands::HandoffSelect {
            manifest,
            project,
            handoff: handoff_path,
            version,
        } => {
            let manifest = Manifest::load(&manifest)?;
            let mut releases: Vec<handoff::GithubRelease> = read_stdin_json()?;
            if releases.len() != 1 {
                return Err(
                    "AR175 signed channel handoff requires exactly one release response".into(),
                );
            }
            let release = releases.pop().unwrap();
            for row in handoff::select(&manifest, &project, &handoff_path, &version, &release)? {
                println!("{}\t{}\t{}\t{}\t{}", row.0, row.1, row.2, row.3, row.4);
            }
        }
        Commands::Render {
            manifest,
            project,
            pool_dir,
            output_dir,
            publication_epoch,
            component,
        } => {
            let manifest = Manifest::load(&manifest)?;
            if let Some(project) = project.as_deref() {
                manifest.project(project)?;
            }
            let component = manifest.component(component.as_deref())?;
            archive::render(
                &manifest,
                &pool_dir,
                &output_dir,
                &component,
                publication_epoch,
            )?;
            println!(
                "{}: rendered suite {}, component {}",
                manifest.domain.host, manifest.release.suite, component
            );
        }
        Commands::ReleaseTime {
            manifest,
            release,
            publication_epoch,
            now_epoch,
            max_age_seconds,
        } => {
            let manifest = Manifest::load(&manifest)?;
            release_time::validate(
                &manifest,
                &release,
                publication_epoch,
                now_epoch,
                max_age_seconds,
            )?;
        }
        Commands::Plan {
            manifest,
            project,
            archive_dir,
            publication_epoch,
            format,
        } => {
            let manifest = Manifest::load(&manifest)?;
            let plan = archive::plan(
                &manifest,
                &archive_dir,
                project.as_deref(),
                publication_epoch,
            )?;
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&plan)
                        .map_err(|error| format!("AR140 cannot encode plan: {error}"))?
                );
            } else {
                print_plan(&plan);
            }
        }
        Commands::SnapshotPrepare {
            manifest,
            baseline,
            project,
            incoming_pool,
            retire_project,
            output_pool,
        } => snapshot::prepare(
            &manifest,
            project.as_deref(),
            incoming_pool.as_deref(),
            retire_project.as_deref(),
            &output_pool,
            &baseline,
        )?,
        Commands::SnapshotGuard {
            manifest,
            baseline,
            plan,
        } => {
            for entry in snapshot::guard(&manifest, &baseline, &plan)?
                .into_iter()
                .filter(|entry| !entry.skip)
            {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    entry.phase, entry.local, entry.key, entry.content_type, entry.size
                );
            }
        }
        Commands::SnapshotCommitGuard { manifest, baseline } => {
            println!(
                "{}",
                snapshot::commit_guard(&manifest, &baseline)?
                    .unwrap_or_else(|| "ABSENT".to_string())
            );
        }
        Commands::VerifyCandidate {
            manifest,
            archive_dir,
            publication_epoch,
        } => snapshot::verify_candidate(&manifest, &archive_dir, publication_epoch)?,
        Commands::VerifyPublication {
            manifest,
            archive_dir,
            publication_epoch,
            project,
            base_url,
            local_only,
        } => {
            if local_only {
                snapshot::verify_candidate(&manifest, &archive_dir, publication_epoch)?;
                println!("signed domain candidate verified; no network writes");
            } else {
                snapshot::verify_publication(
                    &manifest,
                    &archive_dir,
                    publication_epoch,
                    project.as_deref(),
                    base_url.as_deref(),
                )?;
            }
        }
        Commands::ReceiptInventory {
            manifest,
            archive_dir,
            publication_epoch,
            project,
        } => {
            let manifest = Manifest::load(&manifest)?;
            let project = project.as_deref().filter(|value| !value.is_empty());
            let inventory =
                receipt::inventory(&manifest, &archive_dir, project, publication_epoch)?;
            println!(
                "{}",
                serde_json::to_string(&inventory)
                    .map_err(|error| format!("AR180 cannot encode the inventory: {error}"))?
            );
        }
        Commands::Receipt(args) => write_receipt(&args)?,
        Commands::AurProject {
            channel,
            project,
            tag,
        } => {
            let channel = aur::Channel::load(&channel)?;
            let project = channel.project(&project)?;
            project.version(&tag)?;
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                project.source_repo,
                project.release_workflow,
                project.built_from.git_ref(&tag),
                if project.source_archive {
                    aur::Project::source_archive_path(&tag)
                } else {
                    "-".into()
                },
                project.pkgbuild,
                project.package
            );
        }
        Commands::AurCheck {
            channel,
            project,
            tag,
            pkgbuild,
            srcinfo,
            source_archive,
            aur,
        } => {
            let channel = aur::Channel::load(&channel)?;
            let release: channel::Release = read_stdin_json()?;
            let verdict = aur::check(
                channel.project(&project)?,
                &tag,
                &release,
                source_archive.as_deref(),
                &aur::Files {
                    pkgbuild: &pkgbuild,
                    srcinfo: &srcinfo,
                },
                &aur::Files {
                    pkgbuild: &aur.join("PKGBUILD"),
                    srcinfo: &aur.join(".SRCINFO"),
                },
            )?;
            println!(
                "{}",
                serde_json::to_string(&verdict)
                    .map_err(|error| format!("AR233 cannot encode the verdict: {error}"))?
            );
        }
        Commands::CratesProject {
            channel,
            project,
            tag,
        } => {
            let channel = crates_io::Channel::load(&channel)?;
            let project = channel.project(&project)?;
            println!(
                "{}\t{}\t{}",
                project.source_repo,
                project.version(&tag)?,
                project.crates.join(" ")
            );
        }
        Commands::CratesCheck {
            channel,
            project,
            tag,
            commit,
            served,
        } => {
            let channel = crates_io::Channel::load(&channel)?;
            let release: channel::Release = read_stdin_json()?;
            let verdict =
                crates_io::check(channel.project(&project)?, &tag, &commit, &release, &served)?;
            println!(
                "{}",
                serde_json::to_string(&verdict)
                    .map_err(|error| format!("AR302 cannot encode the verdict: {error}"))?
            );
        }
        Commands::CratesReceipt(args) => {
            let channel = crates_io::Channel::load(&args.channel)?;
            let project = channel.project(&args.project)?;
            project.version(&args.tag)?;
            write_release_receipt(&args, project.target())?;
        }
        Commands::RegistryProject {
            channel,
            project,
            tag,
        } => {
            let channel = registry::Channel::load(&channel)?;
            let project = channel.project(&project)?;
            let version = project.version(&tag)?;
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                project.source_repo,
                project.release_workflow,
                project.built_from.git_ref(&tag),
                version,
                project.archive_name(version),
                channel.site.base_url,
                channel.site.bucket,
                channel.site.account_id
            );
        }
        Commands::RegistryCrates {
            channel,
            project,
            index,
        } => {
            let channel = registry::Channel::load(&channel)?;
            for name in channel.project(&project)?.crates(&index)? {
                println!("{name}={}", registry::index_path(&name));
            }
        }
        Commands::RegistryCheck {
            channel,
            project,
            tag,
            released,
            served,
            output,
        } => {
            let channel = registry::Channel::load(&channel)?;
            let release: channel::Release = read_stdin_json()?;
            let verdict = registry::check(
                channel.project(&project)?,
                &tag,
                &release,
                &released,
                &served,
                &output,
            )?;
            println!(
                "{}",
                serde_json::to_string(&verdict)
                    .map_err(|error| format!("AR324 cannot encode the verdict: {error}"))?
            );
        }
        Commands::RegistryReceipt(args) => {
            let channel = registry::Channel::load(&args.channel)?;
            let project = channel.project(&args.project)?;
            project.version(&args.tag)?;
            write_release_receipt(&args, channel.target(project))?;
        }
        Commands::HomebrewReceipt(args) => {
            let channel = homebrew::Channel::load(&args.channel)?;
            let project = channel.project(&args.project)?;
            project.version(&args.tag)?;
            write_release_receipt(&args, channel.target(project))?;
        }
        Commands::AurReceipt(args) => {
            let channel = aur::Channel::load(&args.channel)?;
            let project = channel.project(&args.project)?;
            project.version(&args.tag)?;
            write_release_receipt(&args, project.target())?;
        }
        Commands::SparkleReceipt(args) => {
            let channel = sparkle::Channel::load(&args.channel)?;
            let project = channel.project(&args.project)?;
            project.version(&args.tag)?;
            write_release_receipt(&args, channel.target(project))?;
        }
        Commands::SparkleProject {
            channel,
            project,
            tag,
        } => {
            let channel = sparkle::Channel::load(&channel)?;
            let project = channel.project(&project)?;
            project.version(&tag)?;
            // A dash, because the shell merges empty columns.
            let (workflow, git_ref, inbox) = match channel.origin(project)? {
                sparkle::Origin::Github {
                    workflow,
                    built_from,
                } => (workflow, built_from.git_ref(&tag), "-"),
                sparkle::Origin::Handover { inbox, .. } => ("-", "-".into(), inbox),
            };
            println!(
                "{}\t{workflow}\t{git_ref}\t{}\t{}\t{}\t{}\t{}\t{inbox}",
                project.source_repo,
                project.archive_name(&tag),
                project.app,
                channel.site.base_url,
                channel.site.bucket,
                channel.site.account_id
            );
        }
        Commands::HandoverCheck {
            channel,
            project,
            tag,
            statement,
            signature,
        } => {
            let channel = sparkle::Channel::load(&channel)?;
            let project = channel.project(&project)?;
            let sparkle::Origin::Handover { key, .. } = channel.origin(project)? else {
                return Err(format!("AR350 {} hands nothing over", project.name));
            };
            let release = handover::release(&statement, &signature, &key, &project.name, &tag)?;
            println!(
                "{}",
                serde_json::to_string(&release)
                    .map_err(|error| format!("AR350 cannot encode the release: {error}"))?
            );
        }
        Commands::SparkleCheck {
            channel,
            project,
            tag,
            archive,
            signature,
            hosting,
            info,
            current_feed,
            feed,
        } => {
            let channel = sparkle::Channel::load(&channel)?;
            let release: channel::Release = read_stdin_json()?;
            let (verdict, rendered) = sparkle::check(
                &channel,
                channel.project(&project)?,
                &tag,
                hosting,
                &release,
                &sparkle::Files {
                    archive: &archive,
                    signature: &signature,
                    info: &info,
                    current_feed: &current_feed,
                },
            )?;
            std::fs::write(&feed, rendered)
                .map_err(|error| format!("AR263 cannot write {}: {error}", feed.display()))?;
            println!(
                "{}",
                serde_json::to_string(&verdict)
                    .map_err(|error| format!("AR263 cannot encode the verdict: {error}"))?
            );
        }
        Commands::HomebrewProject {
            channel,
            project,
            tag,
        } => {
            let channel = homebrew::Channel::load(&channel)?;
            let project = channel.project(&project)?;
            project.version(&tag)?;
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                project.source_repo,
                project.release_workflow,
                project.built_from.git_ref(&tag),
                project.formula,
                project.cask.as_deref().unwrap_or("-"),
                channel.tap(project),
                channel.tap.branch
            );
        }
        Commands::HomebrewCheck {
            channel,
            project,
            tag,
            formula,
            tap_formula,
            cask,
            tap_cask,
        } => {
            let channel = homebrew::Channel::load(&channel)?;
            let release: channel::Release = read_stdin_json()?;
            let project = channel.project(&project)?;
            let verdict = homebrew::check(
                project,
                &tag,
                &release,
                &homebrew::Files {
                    formula: &formula,
                    tap_formula: &tap_formula,
                    cask: cask.as_deref().zip(tap_cask.as_deref()),
                },
            )?;
            println!(
                "{}",
                serde_json::to_string(&verdict)
                    .map_err(|error| format!("AR202 cannot encode the verdict: {error}"))?
            );
        }
    }
    Ok(())
}

/// A workflow passes absent values as empty strings.
fn present(value: Option<&String>) -> Option<&str> {
    value.map(String::as_str).filter(|value| !value.is_empty())
}

fn write_release_receipt(args: &ReleaseReceiptArgs, target: channel::Target<'_>) -> Result<()> {
    let verdict = present(args.verdict.as_ref())
        .map(serde_json::from_str)
        .transpose()
        .map_err(|error| format!("AR204 cannot parse the verdict: {error}"))?;
    let pull_request = present(args.pull_request.as_ref())
        .map(str::parse)
        .transpose()
        .map_err(|error| format!("AR204 malformed pull request number: {error}"))?;
    let receipt = channel::compose(
        target,
        channel::Request {
            project: &args.project,
            tag: &args.tag,
            check: &args.check_result,
            publish: &args.publish_result,
            failed_step: present(args.failed_step.as_ref()),
            verdict,
            pull_request,
            run: args.run.describe(),
            finished_epoch: args.run.finished_epoch,
        },
    )?;
    println!(
        "{}",
        serde_json::to_string_pretty(&receipt)
            .map_err(|error| format!("AR204 cannot encode the receipt: {error}"))?
    );
    Ok(())
}

fn write_receipt(args: &ReceiptArgs) -> Result<()> {
    let manifest = Manifest::load(&args.manifest)?;
    let inventory = present(args.inventory.as_ref())
        .map(serde_json::from_str)
        .transpose()
        .map_err(|error| format!("AR181 cannot parse the inventory: {error}"))?;
    let receipt = receipt::compose(
        &manifest,
        receipt::Request {
            project: present(args.project.as_ref()),
            retire_project: present(args.retire_project.as_ref()),
            preflight: &args.preflight_result,
            publish: &args.publish_result,
            failed_step: present(args.failed_step.as_ref()),
            inventory,
            run: args.run.describe(),
            finished_epoch: args.run.finished_epoch,
        },
    )?;
    println!(
        "{}",
        serde_json::to_string_pretty(&receipt)
            .map_err(|error| format!("AR181 cannot encode the receipt: {error}"))?
    );
    Ok(())
}

fn read_stdin_json<T: for<'de> Deserialize<'de>>() -> Result<T> {
    let mut input = String::new();
    io::stdin()
        .take(64 * 1024 * 1024)
        .read_to_string(&mut input)
        .map_err(|error| format!("AR170 cannot read input: {error}"))?;
    serde_json::from_str(&input).map_err(|error| format!("AR170 cannot parse input: {error}"))
}

fn select_tags(keep: usize) -> Result<()> {
    if keep == 0 {
        return Err("AR170 --keep must be at least 1".into());
    }
    let releases: Vec<ReleaseListing> = read_stdin_json()?;
    let mut stable = releases
        .into_iter()
        .filter(|release| !release.is_draft && !release.is_prerelease)
        .map(|release| {
            if release.tag_name.is_empty()
                || release.tag_name.contains('/')
                || release.tag_name.starts_with('-')
            {
                return Err(format!("AR170 unsafe tag name {:?}", release.tag_name));
            }
            let published = release.published_at.ok_or_else(|| {
                format!(
                    "AR170 stable release {:?} has no publication date",
                    release.tag_name
                )
            })?;
            if published.is_empty() {
                return Err(format!(
                    "AR170 stable release {:?} has no publication date",
                    release.tag_name
                ));
            }
            Ok((published, release.tag_name))
        })
        .collect::<Result<Vec<_>>>()?;
    if stable.is_empty() {
        return Err("AR170 the project has no stable release".into());
    }
    stable.sort_by(|left, right| right.0.cmp(&left.0).then(left.1.cmp(&right.1)));
    for (_, tag) in stable.into_iter().take(keep) {
        println!("{tag}");
    }
    Ok(())
}

fn select_assets(packages: &[String], architectures: &[String]) -> Result<()> {
    if packages.is_empty() || architectures.is_empty() {
        return Err("AR170 packages and architectures must not be empty".into());
    }
    static ASSET: OnceLock<Regex> = OnceLock::new();
    let pattern = ASSET.get_or_init(|| {
        Regex::new(
            r"^(?P<package>[a-z0-9][a-z0-9+.-]+)_(?P<version>[0-9][A-Za-z0-9.+~:-]*)_(?P<arch>[a-z0-9][a-z0-9-]*)\.deb$",
        )
        .expect("static regex")
    });
    let packages = packages.iter().collect::<BTreeSet<_>>();
    let architectures = architectures.iter().collect::<BTreeSet<_>>();
    let releases: Vec<AssetRelease> = read_stdin_json()?;
    let mut chosen = Vec::new();
    let mut identities = BTreeMap::new();
    for release in releases {
        if release.tag_name.is_empty() {
            return Err("AR170 a release carries no tag name".into());
        }
        for asset in release.assets {
            if !asset.name.ends_with(".deb") {
                continue;
            }
            let captures = pattern.captures(&asset.name).ok_or_else(|| {
                format!(
                    "AR170 {}: asset {:?} is not a canonical Debian name",
                    release.tag_name, asset.name
                )
            })?;
            let package = captures.name("package").unwrap().as_str();
            let version = captures.name("version").unwrap().as_str();
            let arch = captures.name("arch").unwrap().as_str();
            if !packages.contains(&package.to_string()) {
                continue;
            }
            if arch != "all" && !architectures.contains(&arch.to_string()) {
                continue;
            }
            let identity = (package.to_string(), version.to_string(), arch.to_string());
            if let Some(previous) = identities.insert(identity.clone(), release.tag_name.clone()) {
                return Err(format!(
                    "AR170 {} appears in {} and {previous}",
                    asset.name, release.tag_name
                ));
            }
            chosen.push((
                release.tag_name.clone(),
                asset.name,
                identity.0,
                identity.1,
                identity.2,
            ));
        }
    }
    if chosen.is_empty() {
        return Err("AR170 no stable release carries a declared .deb".into());
    }
    let present = chosen
        .iter()
        .map(|row| row.2.as_str())
        .collect::<BTreeSet<_>>();
    let missing = packages
        .iter()
        .filter(|package| !present.contains(package.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(format!(
            "AR170 required packages are absent: {}",
            missing.into_iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    for row in chosen {
        println!("{}\t{}\t{}\t{}\t{}", row.0, row.1, row.2, row.3, row.4);
    }
    Ok(())
}

fn asset_digest(name: &str) -> Result<()> {
    let payload: Value = read_stdin_json()?;
    let assets = payload
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| "AR180 release response carries no assets array".to_string())?;
    let matches = assets
        .iter()
        .filter(|asset| asset.get("name").and_then(Value::as_str) == Some(name))
        .collect::<Vec<_>>();
    if matches.len() != 1 {
        return Err(format!(
            "AR180 release response names {name:?} {} times",
            matches.len()
        ));
    }
    let digest = matches[0]
        .get("digest")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if digest.is_empty() {
        println!();
    } else if let Some(value) = digest.strip_prefix("sha256:") {
        println!("{value}");
    } else {
        return Err(format!("AR180 unsupported asset digest: {digest:?}"));
    }
    Ok(())
}

fn print_plan(plan: &archive::PublicationPlan) {
    for entry in &plan.entries {
        println!(
            "{}\t{}\t{}\t{}\t{}",
            entry.phase, entry.local, entry.key, entry.content_type, entry.size
        );
    }
}
