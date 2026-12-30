#!/usr/bin/env bash
# Checks what a project's release would change in the AUR, and writes nothing
# outside the given output directory.
#
#   check-aur.sh --project <name> --tag <tag> --output-dir <new directory>
#
# It needs a GH_TOKEN with public read access and no AUR key. PKGBUILD is
# compared, never executed. Afterwards the directory holds the verdict, the
# exact difference to the AUR and, if there is one, the change to publish.
set -euo pipefail

fail() { printf '::error::AR240 %s\n' "$*" >&2; exit 1; }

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
channel="$root/channels/aur.toml"
[[ -x "$tool" && ! -L "$tool" ]] \
  || fail 'the Rust archive tool is missing; build it with cargo build --release --locked'

# Validates project and tag before either reaches gh or git.
row=$("$tool" aur-project --channel "$channel" --project "$project" --tag "$tag") \
  || fail 'the request does not match the channel manifest'
IFS=$'\t' read -r source_repo workflow source_ref source_archive pkgbuild package <<< "$row"

mkdir -p "$output"
gh release view "$tag" -R "$source_repo" \
  --json tagName,isDraft,isPrerelease,assets > "$output/release.json" \
  || fail "cannot read release $tag of $source_repo"
commit=$(gh api "repos/$source_repo/commits/refs/tags/$tag" --jq .sha) \
  || fail "cannot resolve $tag"
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || fail "$tag does not resolve to a commit"

# The anchor of trust: both files were built by this workflow, on a hosted
# runner, from the commit the tag names today.
for asset in "$pkgbuild" "$project.SRCINFO"; do
  gh release download "$tag" -R "$source_repo" --pattern "$asset" --output "$output/$asset" \
    || fail "$tag carries no $asset"
  gh attestation verify "$output/$asset" --repo "$source_repo" \
    --signer-workflow "$source_repo/$workflow" --source-ref "$source_ref" \
    --source-digest "$commit" --deny-self-hosted-runners >/dev/null \
    || fail "the attestation of $asset does not match $tag"
done

# GitHub makes this archive from the tag and lists no checksum for it, so it is
# measured. It is hashed, never unpacked.
source_args=()
if [[ "$source_archive" != - ]]; then
  curl -fsSL --proto '=https' --retry 3 --max-time 300 --max-filesize 1G \
    "https://github.com/$source_repo/$source_archive" -o "$output/source.tar.gz" \
    || fail "cannot read the source archive of $tag"
  source_args=(--source-archive "$output/source.tar.gz")
fi

# The AUR answers for an unknown package with an empty repository.
for attempt in 1 2 3; do
  rm -rf -- "$output/aur"
  if git clone --quiet "https://aur.archlinux.org/$package.git" "$output/aur"; then break; fi
  ((attempt < 3)) || fail "cannot read $package from the AUR"
  sleep $((attempt * 5))
done
while IFS= read -r path; do
  [[ "$path" == PKGBUILD || "$path" == .SRCINFO ]] || fail "unexpected file in the AUR: $path"
done < <(git -C "$output/aur" ls-files)

"$tool" aur-check --channel "$channel" --project "$project" --tag "$tag" \
  --pkgbuild "$output/$pkgbuild" --srcinfo "$output/$project.SRCINFO" --aur "$output/aur" \
  ${source_args[@]+"${source_args[@]}"} \
  < "$output/release.json" > "$output/verdict.json" || fail 'the package was refused'

# Empty for a package the AUR does not have yet.
base=$(git -C "$output/aur" rev-parse --verify --quiet HEAD || true)
install -m 0644 "$output/$pkgbuild" "$output/aur/PKGBUILD"
install -m 0644 "$output/$project.SRCINFO" "$output/aur/.SRCINFO"
git -C "$output/aur" add --all
git -C "$output/aur" diff --cached > "$output/aur.diff"
if [[ "$(jq -r .action "$output/verdict.json")" == unchanged ]]; then
  [[ ! -s "$output/aur.diff" ]] || fail 'the package is unchanged, but the AUR would change'
else
  [[ -s "$output/aur.diff" ]] || fail 'the AUR would not change'
  mkdir "$output/change"
  cp "$output/$pkgbuild" "$output/change/PKGBUILD"
  # Without the dot: an artifact upload leaves hidden files out.
  cp "$output/$project.SRCINFO" "$output/change/SRCINFO"
  jq --arg base "$base" \
    '{$base} + {project, tag, package, version, pkgbuild_sha256, srcinfo_sha256}' \
    "$output/verdict.json" > "$output/change/plan.json"
fi
cat "$output/verdict.json"
