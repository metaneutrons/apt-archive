# release-hub

Formerly `apt-archive`. Today it distributes APT packages; other channels follow.

Builds and signs the APT archives behind `deb.metaneutrons.cc` and
`deb.snapdog.cc`. One repository for every archive domain, one directory per
domain under `domains/`.

Project repositories never upload. They attach their `.deb` files to a GitHub
release with a build provenance attestation; this repository fetches them,
verifies that attestation, renders the archive metadata, signs it, publishes it
to R2 and then checks the public URL against what it just built.

For `ami-rust`, a provenance attestation alone is insufficient. The fetcher
also verifies the protected release workflow's signed `channel-handoff.json`
and accepts only the exact package sizes and SHA-256 identities named there.
The package channel never rebuilds or modifies SDK payloads.

## The trust model

An APT client trusts an archive because of one signature over one file. Being
precise about which file, made with which key, is the whole security argument
here.

**What is signed.** `dists/<suite>/Release` is the only signed object. It lists
every index file of that archive with its SHA256 and SHA512 sum, so a signature
over `Release` transitively covers `Packages` and `Packages.gz`. Each index in
turn lists every package with its own SHA256 and SHA512, which is what covers
the `.deb` files. Nothing else is signed, and nothing else needs to be: a
tampered index or package fails a hash comparison the client makes itself.

`Release` ships in two signed forms. `InRelease` is the clear-signed version
that modern apt fetches, `Release.gpg` the detached signature that older clients
use. Both carry the same bytes underneath.

**What signs it.** A certify-only Ed25519 primary key, kept offline, with one
signing subkey per archive domain. The primary key certifies; it never signs an
archive. Its secret half never leaves the vault, and it is not in this
repository, not in CI and not in any backup that CI can reach.

CI holds nothing but an export of the signing subkeys, per domain in its own
protected environment as `APT_GPG_PRIVATE_KEY`. That this really is a
subkeys-only export is not taken on faith:
[`verify-signing-bundle.sh`](scripts/verify-signing-bundle.sh) checks the
imported material rather than the armor, because an armored block does not show
what is inside it. In the `sec` record of `gpg --with-colons`, field 15 has to
carry a `#`, the marker for a primary key without its secret part. If the `#` is
missing, signing aborts before it starts.

Signing always uses the subkey named in the domain manifest, pinned with a
trailing exclamation mark. Without that pin gpg chooses for itself when several
signing subkeys are present, and the choice is then not the one in the manifest.

**What a client verifies.** With
`Signed-By: /usr/share/keyrings/<domain>-archive-keyring.pgp`, apt checks the
signature on `InRelease` against exactly that keyring and nothing else — not the
system keyring, not a keyserver. The keyring published here is minimised to the
one subkey of that domain, so a compromise of the other domain's subkey does not
extend to this one. From there the client checks each index against its sum in
`Release`, and each package against its sum in the index. Every byte apt
installs is reachable from that one signature.

**What a client cannot verify.** It cannot tell who built the `.deb`, only that
whoever holds the domain subkey published it. The attestation check that binds a
package to a source repository and a workflow identity happens here, in
`fetch-packages.sh`, before the package ever enters the archive. An asset on a
GitHub release only proves that some account was allowed to upload it; the
attestation binds it to a workflow. **Without an attestation the fetch aborts,
it does not warn.** A project is therefore publishable the moment its latest
stable release carries the `.deb` files its manifest entry declares, each one
attested; a fetch run names whatever is missing.

It also cannot detect that a publication has stopped, beyond the window the
archive itself declares. That window is `Valid-Until`, set to exactly 180 days
after each publication. Once it passes, apt refuses the archive rather than
serving indefinitely old metadata. Refreshing it means re-signing, and
re-signing means a new run.

Finally, it cannot notice a rolled-back archive as long as the signature is
valid and the window is open. `Acquire-By-Hash` narrows that: apt fetches index
files under their checksum, so a cached old index cannot be served against a new
`InRelease`.

## Why this is one central repository

An R2 API token can be restricted to buckets, not to prefixes. If every project
got write access, every project would have write access to the whole archive.
Hence the projects publish nothing themselves.

One bucket per archive domain, named after it, with the custom domain attached
to exactly that bucket. Two hostnames over the same objects would be two
repositories with identical content as far as apt is concerned, and one token
for a shared bucket would be one token for both domains.

For the restriction to a bucket to mean anything, the token pair in an
environment has to be issued for exactly that one bucket. An account-wide pair
satisfies the form of the check and not its purpose.

## Layout

```
domains/
  metaneutrons.cc/manifest.toml   projects, bucket, subkey, base URL
  snapdog.cc/manifest.toml
request/                          action: a project asks for a publication
handover/                         action: a project outside GitHub delivers its release
scripts/                          renderer, fetch, sign, publish, verify
src/                              single Rust implementation and contract tests
```

The renderer and the workflows are shared and read the manifest. If a domain
ever needs to split off, its directory moves into a new repository without any
code travelling with it.

`rust-toolchain.toml` and `Cargo.lock` pin the production build. Active source,
CI, publication and recovery paths execute no Python.

[`scripts/README.md`](scripts/README.md) documents every stage in detail: what
the renderer rejects, why by-hash is mirrored under every hash, how the
publication order is chosen and what the follow-up check actually proves.

## Decisions

Each domain serves one shared archive at its root: suite `rolling`, component
`main`, one `Release` and one clock. Projects own disjoint package names, not
URL prefixes. Every publication refreshes the whole archive's validity, including
unchanged packages. Package activity never determines expiry.

Before an import, the publisher restores the previous **signed domain snapshot**
from the authoritative object store. It checks the pinned primary/domain subkey,
every retained payload, both index hashes and `archive-state.json`. Only the
requested project's release assets are fetched from GitHub; other projects keep
their exact bytes. An empty project request refreshes the existing inventory
without any release lookup. A missing `InRelease` permits bootstrap only in a
genuinely empty bucket, never after an authorization error or partial upload.

A one-shot project retirement is declared in the manifest with the SHA-256 of
the exact signed package inventory it may remove. It is available only through
a manual workflow dispatch, cannot be combined with an import and blocks new
imports for that project until the declaration is removed. The transaction
rewrites signed metadata but deliberately leaves old pool and by-hash objects
untouched for later, separately authorised garbage collection.

The pre-write gate rejects changed ownership, version rollback, same-version
replacement, stale clocks, changed generations and immutable-object collisions.
Immutable objects use conditional PUTs; `InRelease` is committed last with an
ETag condition. Domain-scoped workflow concurrency remains mandatory. **Multiple
object PUTs are not an atomic transaction**: failure can leave unreferenced
objects or inconsistent detached metadata. Never delete objects or overwrite a
conflict to force a retry; restore and qualify a fresh transaction. See the
[transaction and recovery contract](scripts/README.md#shared-domain-transactions).

`Suite` and `Codename` are `rolling`. In the Debian world `stable` is a term of
art for the current Debian release and is misleading for a rolling archive of
one's own. From the first published stanza onwards this is frozen.

`Acquire-By-Hash` is mandatory, for the reason given above.

`Date` and `Valid-Until` are set afresh on every publication, a re-signature
included, from a publication time created internally immediately beforehand.
Neither a dispatch payload nor a commit timestamp can supply that clock.

There is no cron. GitHub disables scheduled workflows in public repositories
after 60 days without a commit, and only commits count as activity. The trigger
comes from the project after its release, or from an external watchdog asking
for a re-signature, both through `repository_dispatch`.

## Receipts

Every run whose request was accepted appends one JSON receipt to the private
repository `release-ledger`, failed runs included. It names the project, the
versions and checksums, the workflow run, the step that failed and what clients
see: `verified`, `unchanged` or `unverified`. Only `unverified` needs somebody to
look at the public archive.

The receipt job runs after the publication, holds no publication credential and
cannot undo anything. If it fails, the run turns red and the publication stands.
Its deploy key reaches the ledger only and lives in the environment
`release-ledger` as `LEDGER_DEPLOY_KEY`. A refused request, for example an
unknown project, gets no receipt because nothing was attempted.

## Using an archive

```
# /etc/apt/sources.list.d/metaneutrons.sources
Types: deb
URIs: https://deb.metaneutrons.cc
Suites: rolling
Components: main
Signed-By: /usr/share/keyrings/metaneutrons-archive-keyring.pgp
```

One keyring package per domain. Both subkey fingerprints are published together
with the primary fingerprint, because `gpgv` and `sqv` name the *signing subkey*
in an error, not the primary key — a `NO_PUBKEY` message therefore quotes an ID
that does not appear on the primary.

The binary OpenPGP keyring file carries the same `.pgp` name in the archive and
in the keyring package, so `Signed-By` points at the file the package installs
without any renaming.

A project's `packages` list is exhaustive. Every name in it has to appear at
least once as a matching `.deb` in the stable releases under consideration.
Optional packages are not silently tolerated; if they are ever needed, they get
a manifest field of their own.

## Copyright

Copyright © 2026 Fabian Schmieder. All rights reserved.

This repository is not open source and carries no licence; see
[`LICENSE`](LICENSE).
