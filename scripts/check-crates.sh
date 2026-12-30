#!/usr/bin/env bash
# Checks that crates.io serves the crates of a project's release, published by
# that project from the tagged commit. It writes nothing outside the given
# output directory.
#
#   check-crates.sh --project <name> --tag <tag> --output-dir <new directory>
#
# It needs a GH_TOKEN with public read access and no crates.io token. The
# archives are hashed, never unpacked.
set -euo pipefail

fail() { printf '::error::AR310 %s\n' "$*" >&2; exit 1; }

project=''; tag=''; output=''
while (($#)); do
  [[ $# -ge 2 && -n "$2" ]] || fail "$1 requires a value"
  case "$1" in
    --project)    project=$2 ;;
    --tag)        tag=$2 ;;
    --output-dir) output=$2 ;;
    *) fail "unknown argument: $1" ;;
  esac
  shift 2
done
for name in project tag output; do
  [[ -n "${!name}" ]] || fail "--$name is required"
done
[[ ! -e "$output" && ! -L "$output" ]] || fail 'output-dir must be a new path'

root=$(unset CDPATH; cd -- "$(dirname -- "$0")/.." && pwd -P)
tool=${AR_ARCHIVE_TOOL:-"$root/target/release/apt-archive-tool"}
channel="$root/channels/crates.toml"
[[ -x "$tool" && ! -L "$tool" ]] \
  || fail 'the Rust archive tool is missing; build it with cargo build --release --locked'

# Validates project and tag before either reaches gh or curl.
row=$("$tool" crates-project --channel "$channel" --project "$project" --tag "$tag") \
  || fail 'the request does not match the channel manifest'
IFS=$'\t' read -r source_repo version crates <<< "$row"

mkdir -p "$output/served"
gh release view "$tag" -R "$source_repo" \
  --json tagName,isDraft,isPrerelease,assets > "$output/release.json" \
  || fail "cannot read release $tag of $source_repo"
commit=$(gh api "repos/$source_repo/commits/refs/tags/$tag" --jq .sha) \
  || fail "cannot resolve $tag"

# crates.io asks clients to name themselves and to stay below one request a second.
get() {
  curl -fsSL --proto '=https' --retry 5 --retry-delay 5 --max-time 120 --max-filesize 100M \
    -A 'release-hub (https://github.com/metaneutrons/release-hub)' "$1" -o "$2"
}
for crate in $crates; do
  get "https://crates.io/api/v1/crates/$crate/$version" "$output/served/$crate.json" \
    || fail "crates.io does not answer for $crate $version"
  get "https://static.crates.io/crates/$crate/$crate-$version.crate" "$output/served/$crate.crate" \
    || fail "crates.io does not serve $crate $version"
  sleep 1
done

"$tool" crates-check --channel "$channel" --project "$project" --tag "$tag" \
  --commit "$commit" --served "$output/served" \
  < "$output/release.json" > "$output/verdict.json" || fail 'the crates were refused'
cat "$output/verdict.json"
