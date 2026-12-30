#!/usr/bin/env bash
# Checks what a project's release would add to the Cargo registry, and writes
# nothing outside the given output directory.
#
#   check-registry.sh --project <name> --tag <tag> --output-dir <new directory>
#
# It needs a GH_TOKEN with public read access and no publication credential.
# The crates are hashed, never unpacked. Afterwards the directory holds the
# verdict, the exact difference to the public index and, for a change, change/
# with all that publish-registry.sh needs.
set -euo pipefail

fail() { printf '::error::AR330 %s\n' "$*" >&2; exit 1; }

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
channel="$root/channels/registry.toml"
[[ -x "$tool" && ! -L "$tool" ]] \
  || fail 'the Rust archive tool is missing; build it with cargo build --release --locked'

# Validates project and tag before either reaches gh.
row=$("$tool" registry-project --channel "$channel" --project "$project" --tag "$tag") \
  || fail 'the request does not match the channel manifest'
IFS=$'\t' read -r source_repo workflow source_ref version archive base_url bucket account_id <<< "$row"

mkdir -p "$output/released" "$output/served" "$output/index"
gh release view "$tag" -R "$source_repo" \
  --json tagName,isDraft,isPrerelease,assets > "$output/release.json" \
  || fail "cannot read release $tag of $source_repo"
gh release download "$tag" -R "$source_repo" --pattern "$archive" \
  --output "$output/archive.tar" || fail "$tag carries no $archive"

# An annotated tag resolves to a tag object; the commits endpoint peels it.
commit=$(gh api "repos/$source_repo/commits/refs/tags/$tag" --jq .sha) \
  || fail "cannot resolve $tag"
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || fail "$tag does not resolve to a commit"

# Built by this workflow, on a hosted runner, from the commit the tag names today.
gh attestation verify "$output/archive.tar" --repo "$source_repo" \
  --signer-workflow "$source_repo/$workflow" --source-ref "$source_ref" \
  --source-digest "$commit" --deny-self-hosted-runners >/dev/null \
  || fail "the attestation of $archive does not match $tag"

# The tool accepts no name outside the project's namespace. Only the members that
# follow from the names are read, each into a name chosen here.
tar -xOf "$output/archive.tar" index.jsonl > "$output/released/index.jsonl" \
  || fail "$archive holds no index.jsonl"
crates=$("$tool" registry-crates --channel "$channel" --project "$project" \
  --index "$output/released/index.jsonl") || fail 'index.jsonl was refused'
expected=$({ echo index.html; echo index.jsonl; for crate in $crates; do echo "${crate%%=*}-$version.crate"; done; } | LC_ALL=C sort)
[[ "$(tar -tf "$output/archive.tar" | LC_ALL=C sort)" == "$expected" ]] \
  || fail "$archive does not hold exactly its crates, index.jsonl and index.html"
for member in $expected; do
  tar -xOf "$output/archive.tar" "$member" > "$output/released/$member" || fail "cannot read $member"
done

# Only a 404 means that there is nothing yet.
get() {
  local status
  status=$(curl --silent --show-error --max-time 120 --proto '=https' --retry 3 \
    --header 'Cache-Control: no-cache' --output "$2" --write-out '%{http_code}' "$1") \
    || fail "cannot read $1"
  case "$status" in
    200) ;;
    404) rm -f -- "$2" ;;
    *) fail "$1 answers HTTP $status" ;;
  esac
}
get "$base_url/index.html" "$output/served/index.html"
: > "$output/index.diff"
for crate in $crates; do
  name=${crate%%=*}
  get "$base_url/${crate#*=}" "$output/served/$name.index"
  get "$base_url/crates/$name/$name-$version.crate" "$output/served/$name.crate"
done

"$tool" registry-check --channel "$channel" --project "$project" --tag "$tag" \
  --released "$output/released" --served "$output/served" --output "$output/index" \
  < "$output/release.json" > "$output/verdict.json" || fail 'the crates were refused'

for crate in $crates; do
  name=${crate%%=*}; current="$output/served/$name.index"
  [[ -f "$current" ]] || current=/dev/null
  diff -u --label "public $name" --label "released $name" "$current" "$output/index/$name.index" \
    >> "$output/index.diff" || true
done
current="$output/served/index.html"
[[ -f "$current" ]] || current=/dev/null
diff -u --label 'public page' --label 'released page' "$current" "$output/released/index.html" \
  >> "$output/index.diff" || true

if [[ "$(jq -r .action "$output/verdict.json")" != unchanged ]]; then
  mkdir "$output/change"
  cp "$output"/released/*.crate "$output"/index/*.index "$output/released/index.html" "$output/change/"
  jq --arg base_url "$base_url" --arg bucket "$bucket" --arg account_id "$account_id" \
    '{project, tag, version, crates, page, $base_url, $bucket, $account_id}' \
    "$output/verdict.json" > "$output/change/plan.json"
fi

cat "$output/verdict.json"
