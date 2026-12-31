# Rust archive production

`apt-archive-tool` is the sole implementation of manifest validation, release
selection, Debian metadata parsing, rendering, snapshot recovery, upload
planning and publication verification. The shell scripts retain only process
orchestration for GitHub, GPG, AWS and curl.

Build it once from the repository root:

```bash
cargo build --release --locked
export AR_ARCHIVE_TOOL="$PWD/target/release/apt-archive-tool"
```

The checked-in `rust-toolchain.toml` and `Cargo.lock` are the complete Rust input
pin. No container or interpreter is downloaded at runtime.

## Transaction

One domain has one signed inventory and one publication clock.

1. `fetch-packages.sh` selects stable, attested release assets.
2. For `ami-rust`, selection is stricter: the newest stable release must carry
   `channel-handoff.json` plus its Sigstore bundle. Cosign verifies the fixed
   protected-workflow identity. The Rust tool then requires the signed APT
   identities to equal the public GitHub Release sizes and SHA-256 digests.
   Package bytes are downloaded unchanged; the archive never rebuilds an SDK.
3. `snapshot-prepare` authenticates the last `InRelease` directly from R2,
   restores every signed index and retained package, rejects rollback and
   same-version replacement, merges the new import and applies the manifest's
   retention window. An empty request performs a metadata-only refresh.
   A manifest-pinned `--retire-project` request removes only the exact declared
   inventory, cannot import packages and leaves physical objects untouched.
4. `render-archive.sh` creates the pool, indexes, both by-hash trees,
   `archive-state.json`, landing page and unsigned `Release`.
5. `sign-archive.sh` verifies the subkey-only signing bundle and creates
   `Release.gpg`, `InRelease` and the minimal domain keyring.
6. `publish-archive.sh` verifies the complete local trust graph, checks the
   restored generation and immutable-object collisions, uploads objects before
   metadata and commits `InRelease` last with an ETag condition.
7. `verify-publication.sh` downloads every public object with bounded reads and
   requires byte identity with the signed candidate.

Multiple object PUTs are not atomic. A failed run may leave unreferenced pool
or by-hash objects. Never delete or overwrite them to force a retry. Prepare a
fresh transaction from the last valid `InRelease`. If the marker is absent in a
nonempty bucket, stop for explicit recovery.

## Renderer contract

The input pool contains every retained `.deb`. Package ownership is declared in
the domain manifest. The Rust reader accepts `control.tar`, `.gz`, `.xz`,
`.bz2` and `.zst`, with bounded archive and control sizes. It rejects:

- undeclared package names or architectures;
- duplicate package/version/architecture identities;
- the same version as both native and `Architecture: all`;
- unsafe Debian fields and caller-supplied computed index fields;
- overlapping ownership, disabled by-hash or an existing output directory.

The pure-Rust gzip implementation has deterministic headers and locked crate
inputs. Equal pool bytes and publication epoch therefore produce equal archive
bytes across supported build hosts.

## Commands

```bash
scripts/fetch-packages.sh \
  --manifest domains/metaneutrons.cc/manifest.toml \
  --project ami-rust --pool-dir /new/incoming

target/release/apt-archive-tool snapshot-prepare \
  --manifest domains/metaneutrons.cc/manifest.toml \
  --project ami-rust --incoming-pool /new/incoming \
  --output-pool /new/pool --baseline /new/baseline.json

# One-shot reset declared under [[retirements]] in the manifest:
target/release/apt-archive-tool snapshot-prepare \
  --manifest domains/metaneutrons.cc/manifest.toml \
  --retire-project ami-rust \
  --output-pool /new/pool --baseline /new/baseline.json

scripts/render-archive.sh \
  --manifest domains/metaneutrons.cc/manifest.toml \
  --pool-dir /new/pool --output-dir /new/archive \
  --publication-epoch 1700000000

scripts/publish-archive.sh \
  --manifest domains/metaneutrons.cc/manifest.toml \
  --archive-dir /new/archive --baseline /new/baseline.json \
  --publication-epoch 1700000000 --preflight
```

`--preflight` performs all local, bucket, generation and immutable-object
checks and writes nothing.

## Homebrew dry run

`check-homebrew.sh` shows what a release would change in the Homebrew tap. It
holds no tap credential and writes only to its output directory. The workflow
`homebrew.yml` runs the same script.

```bash
scripts/check-homebrew.sh --project cnlman --tag v0.3.0 --output-dir /new/check
```

Projects are declared in `channels/homebrew.toml`. The formula must be a release
asset attested by the declared workflow for the tagged commit. Every archive it
installs has to belong to the same release with the released SHA-256. An older
version, or a different formula for the version already in the tap, is refused.
A project with a macOS app also declares its `cask`. It is checked the same way,
and formula and cask reach the tap in one pull request.

Two settings exist for projects that follow somebody else's releases.
`versions = "date-revision"` accepts tags such as `v20260529-r4` instead of
`v1.2.3`. `third_party` names a folder on another server from which the package
fetches exactly one file that the project must not distribute. Its checksum has to
be pinned, but no release confirms it: the project vouches for it, and Homebrew and
makepkg check it on the user's machine. Both settings also apply to the AUR, where
the date becomes pkgver and the revision pkgrel.

The result is `create`, `update` or `unchanged`, plus the exact difference.

## Homebrew publication

`publish-homebrew.yml` runs the same check and then carries the change into the
tap. A project starts it after its release is public:

```bash
gh workflow run publish-homebrew.yml -R metaneutrons/release-hub \
  -f project=cnlman -f tag=v0.3.0
```

`publish-homebrew.sh` opens a pull request in the tap, waits for the tap's own
qualification, merges exactly the qualified commit and compares the published
files byte for byte. The key of the tap App exists only in the environment
`release-homebrew`. The checking job, which runs the tap's README generator,
holds no credential.

Every run leaves a receipt under `receipts/homebrew/` in the ledger, failures
included. `public_state` says what the tap shows: `verified`, `unchanged` or, if
the run ended during or after the merge, `unverified`. A failed run is repeated
with the same command; if the tap already carries the files, nothing changes.

## AUR dry run

`check-aur.sh` and the workflow `aur.yml` do the same for the AUR:

```bash
scripts/check-aur.sh --project ugos-cli --tag v0.29.0 --output-dir /new/check
```

Projects are declared in `channels/aur.toml`. PKGBUILD and .SRCINFO must be
attested release assets, agree with each other and install only archives of the
same release with the released SHA-256. An install script, an epoch, a foreign
address, an older version and changed files under the same version are refused.
PKGBUILD is never executed.

A project with `source_archive = true` may also build from the archive GitHub
makes from the tag. That archive is no release asset, so the check downloads and
hashes it.

A repository with two packages, one built from source and one with the released
binary, has two entries. Each names its own `pkgbuild` asset and is requested on
its own, so one can fail or be repeated without the other.

## AUR publication

`publish-aur.yml` runs the same check and then pushes the two checked files:

```bash
gh workflow run publish-aur.yml -R metaneutrons/release-hub \
  -f project=ugos-cli -f tag=v0.29.0
```

The AUR has no pull request and no gate, so a push is public at once.
`publish-aur.sh` therefore pushes only if the AUR still stands where the check
saw it, never forces, and afterwards compares both files byte for byte and the
version the AUR reports. That the package builds is for the project to prove
before it publishes the release.

The AUR key exists only in the environment `release-aur`. It cannot be limited
to one package. The host keys are pinned in `channels/aur.known_hosts`.
Receipts are kept under `receipts/aur/<package>/`; from the push on, a failed
run counts as `unverified`. A failed run is repeated with the same command.

## Sparkle dry run

`check-sparkle.sh` and the workflow `sparkle.yml` do the same for the update
feeds of macOS apps:

```bash
scripts/check-sparkle.sh --project devknx --tag v0.6.0 --output-dir /new/check
```

Projects are declared in `channels/sparkle.toml`. The project signs its app
archive with its own Sparkle key and releases the signature, one line of base64
as `sign_update -p` prints it, as `<archive>.edsig`. Only the public key is known
here, so a break-in here cannot produce an update the installed apps accept.

The archive must be an attested release asset with a valid signature. The app
inside must carry the declared bundle identifier and public key, the version of
the tag and the address of this feed. An older version, a build number that does
not rise and other content under the same version are refused. The feed always
announces exactly one version, the latest.

## Sparkle publication

```bash
gh workflow run publish-sparkle.yml -R metaneutrons/release-hub \
  -f project=devknx -f tag=v0.6.0
```

The bucket holds the feed only: it points to the asset of the public GitHub
release, so no archive is stored twice. While the source repository is private,
nobody could download that asset; then the archive is copied to the bucket under
a name that is never overwritten. Each run asks GitHub which case applies, and a
version that is already announced may move from one place to the other.

`publish-sparkle.sh` first downloads the archive from the address the feed will
name, without credentials, and only then replaces the feed, provided the feed is
still the one the check saw. Making a repository private or deleting a release
breaks the download until the next run. The token of the workflow reads public
repositories only, so the first private project also needs a read credential for
its repository in the check; without one the run stops before it writes. The bucket key
exists only in the environment `release-sparkle`. Receipts are kept under
`receipts/sparkle/<project>/`; from the upload on, a failed run counts as
`unverified`. A failed run is repeated with the same command.

## crates.io

A project publishes its crates itself, with trusted publishing: the run asks
crates.io for a token that expires within the hour, so there is no key to keep.
`cargo publish` also builds the project, and the hub never runs a project's
code. The hub therefore only checks and records the result:

```bash
scripts/check-crates.sh --project png2lvgl --tag v0.3.12 --output-dir /new/check
gh workflow run check-crates.yml -R metaneutrons/release-hub \
  -f project=png2lvgl -f tag=v0.3.12
```

Projects are declared in `channels/crates.toml` with every crate they publish.
Each has to carry the release's version, must not be yanked, and its archive has
to match the published checksum. crates.io records which repository and commit
asked for the token; both have to be the project and the tagged commit. A crate
published with a stored token has no such record and is refused.

Receipts are kept under `receipts/crates/<project>/`.

## Cargo registry

`crates.metaneutrons.cc` is a static sparse registry for crates that are not on
crates.io. Here the hub publishes:

```bash
scripts/check-registry.sh --project ami-rust --tag v0.5.0 --output-dir /new/check
gh workflow run publish-registry.yml -R metaneutrons/release-hub \
  -f project=ami-rust -f tag=v0.5.0
```

Projects are declared in `channels/registry.toml` with a namespace: `aros` allows
the crate `aros` and all named `aros-*`, so a new crate needs no change here and
no project can publish another's. The project packages its crates and releases one
attested tar archive that holds `<crate>-<version>.crate` for each, `index.jsonl`
with their index lines and the registry's landing page `index.html`. The hub never
unpacks a crate or runs a project's code. It checks that each line names the
released archive by its checksum and that every dependency is either in the same
release or on crates.io. That a line repeats the dependencies in the
crate's own manifest is for the project to ensure.

Archives and index lines are written once. A published version with other
content, an older version and a crate of another project are refused.
`publish-registry.sh` uploads all archives, reads them back without credentials
and only then extends the index and replaces the page, provided each file is
still the one the check saw. A run that stopped halfway is completed by the same command.

The hub does not write `config.json`, which only names the download address. The
bucket key exists only in the environment `release-crates`. Receipts are kept
under `receipts/registry/<project>/`; from the upload on, a failed run counts as
`unverified`.

## Releases from another forge

A project on a forge that the hub cannot reach hands its release over. The
action in `handover/` signs a statement with the names and digests of the files
and puts everything into a private inbox, the signature last:

```yaml
- uses: https://github.com/metaneutrons/release-hub/handover@<commit>
  with:
    project: demo
    tag: v1.0.0
    commit: ${{ github.sha }}
    files: |
      dist/demo-1.0.0.dmg
      dist/demo-1.0.0.dmg.edsig
    account-id: ${{ vars.INBOX_ACCOUNT_ID }}
    bucket: release-inbox
    key: ${{ secrets.HANDOVER_KEY }}
    access-key-id: ${{ secrets.INBOX_ACCESS_KEY_ID }}
    secret-access-key: ${{ secrets.INBOX_SECRET_ACCESS_KEY }}
```

The usual request for the channel follows. Only Sparkle takes such releases so
far. The project declares `handover_key` in `channels/sparkle.toml` instead of
`release_workflow` and `built_from`. A new key:

```bash
openssl genpkey -algorithm ed25519 -out handover.pem
openssl pkey -in handover.pem -pubout -outform DER | tail -c 32 | openssl base64 -A
```

`publish-sparkle.yml` copies the files in the environment `release-inbox`, whose
credential can only read. The job that opens them holds no credential. It accepts
nothing before the statement is signed with the key from the manifest and names
this project and tag; after that every check of a GitHub release applies.

This proves less than an attestation: GitHub confirms which run built a file,
while here the holder of the handover key says so. It therefore has to differ
from the Sparkle key, and whoever wants to publish needs both. The projects share
one inbox and could occupy each other's names, but not sign for each other.
The dry run does not read the inbox.

## Requests from projects

The action in `request/` starts one publication and waits for exactly the run it
started. That run already reads the public result back, so the project needs no
check of its own. It takes a published stable release, so it belongs after the
promotion:

```yaml
publish:
  needs: [metadata, promote]
  if: ${{ !cancelled() && needs.promote.result == 'success' }}
  runs-on: ubuntu-24.04
  timeout-minutes: 120
  environment: release
  strategy:
    fail-fast: false
    matrix:
      include:
        - { channel: apt, project: demo }
        - { channel: homebrew, project: demo }
        - { channel: aur, project: demo }
        - { channel: aur, project: demo-bin }
  steps:
    - uses: metaneutrons/release-hub/request@<commit>
      with:
        channel: ${{ matrix.channel }}
        project: ${{ matrix.project }}
        tag: ${{ needs.metadata.outputs.tag }}
        client-id: ${{ vars.ARCHIVE_DISPATCH_CLIENT_ID }}
        private-key: ${{ secrets.ARCHIVE_DISPATCH_PRIVATE_KEY }}
```

A failed channel is repeated with `Re-run failed jobs`. It never touches the
other channels or the release.

A forge that does not resolve actions from GitHub by their short name cannot run
that action. There the workflow creates the App token itself, with the full
address of `actions/create-github-app-token` and
`github-api-url: https://api.github.com`, and passes it to `request/with-token`.

## Local acceptance

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The Rust contract test builds real zstd-compressed Debian packages, renders and
signs a two-architecture archive with a throwaway Ed25519 key, restores and
verifies the complete candidate and proves that a changed package is rejected.
A second contract checks the exact signed ami-rust channel handoff.
