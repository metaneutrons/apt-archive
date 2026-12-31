#!/usr/bin/env bash
# Checks what a project's release would change in the Homebrew tap, and writes
# nothing outside the given output directory.
#
#   check-homebrew.sh --project <name> --tag <tag> --output-dir <new directory>
#
# It needs a GH_TOKEN with public read access and no publication credential.
# Formula and cask are compared, never evaluated. Afterwards the directory holds the
# verdict, the exact difference to the tap and, for a change, change/ with all
# that publish-homebrew.sh needs.
set -euo pipefail

fail() { printf '::error::AR210 %s\n' "$*" >&2; exit 1; }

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
channel="$root/channels/homebrew.toml"
[[ -x "$tool" && ! -L "$tool" ]] \
  || fail 'the Rust archive tool is missing; build it with cargo build --release --locked'

# Validates project and tag before either reaches gh or git.
row=$("$tool" homebrew-project --channel "$channel" --project "$project" --tag "$tag") \
  || fail 'the request does not match the channel manifest'
IFS=$'\t' read -r source_repo workflow source_ref formula cask tap branch <<< "$row"

mkdir -p "$output"
gh release view "$tag" -R "$source_repo" \
  --json tagName,isDraft,isPrerelease,assets > "$output/release.json" \
  || fail "cannot read release $tag of $source_repo"
# An annotated tag resolves to a tag object; the commits endpoint peels it.
commit=$(gh api "repos/$source_repo/commits/refs/tags/$tag" --jq .sha) \
  || fail "cannot resolve $tag"
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || fail "$tag does not resolve to a commit"

# The places in the tap; the release assets carry the same file names.
paths=("Formula/$formula.rb")
if [[ "$cask" != - ]]; then paths+=("Casks/$cask.rb"); fi

# The anchor of trust: these files were built by this workflow, on a hosted
# runner, from the commit the tag names today.
for path in "${paths[@]}"; do
  asset=${path##*/}
  mkdir -p "$output/new/${path%/*}"
  gh release download "$tag" -R "$source_repo" --pattern "$asset" \
    --output "$output/new/$path" || fail "$tag carries no $asset"
  gh attestation verify "$output/new/$path" --repo "$source_repo" \
    --signer-workflow "$source_repo/$workflow" --source-ref "$source_ref" \
    --source-digest "$commit" --deny-self-hosted-runners >/dev/null \
    || fail "the attestation of $asset does not match $tag"
done

git clone --quiet --depth 1 --branch "$branch" "https://github.com/$tap.git" "$output/tap" \
  || fail "cannot read $tap"
cask_args=()
if [[ "$cask" != - ]]; then
  cask_args=(--cask "$output/new/Casks/$cask.rb" --tap-cask "$output/tap/Casks/$cask.rb")
fi
"$tool" homebrew-check --channel "$channel" --project "$project" --tag "$tag" \
  --formula "$output/new/Formula/$formula.rb" --tap-formula "$output/tap/Formula/$formula.rb" \
  ${cask_args[@]+"${cask_args[@]}"} \
  < "$output/release.json" > "$output/verdict.json" || fail 'the release was refused'

for path in "${paths[@]}"; do
  mkdir -p "$output/tap/${path%/*}"
  install -m 0644 "$output/new/$path" "$output/tap/$path"
done
# A tap whose README lists the formulas generates it; another one keeps its own.
if [[ -e "$output/tap/scripts/generate-readme.sh" ]]; then
  (cd "$output/tap" && scripts/generate-readme.sh README.md) \
    || fail 'the tap cannot generate its README'
fi
base=$(git -C "$output/tap" rev-parse HEAD)
git -C "$output/tap" add --all
git -C "$output/tap" diff --cached --name-only > "$output/changed"
git -C "$output/tap" diff --cached > "$output/tap.diff"

action=$(jq -r .action "$output/verdict.json")
if [[ "$action" == unchanged ]]; then
  [[ ! -s "$output/changed" ]] || fail 'nothing is new, but the tap would change'
else
  # Nothing but these files and a generated README may ever change.
  while IFS= read -r changed; do
    [[ "$changed" == README.md ]] || grep -Fxq -- "$changed" <(printf '%s\n' "${paths[@]}") \
      || fail "unexpected change to $changed"
  done < "$output/changed"
  grep -vFxq README.md "$output/changed" || fail 'neither formula nor cask would change'
  cp -R "$output/new" "$output/change"
  cp "$output/tap/README.md" "$output/change/README.md"
  jq -n --arg tap "$tap" --arg branch "$branch" --arg base "$base" \
    --arg source_repo "$source_repo" --slurpfile verdict "$output/verdict.json" \
    '{$tap, $branch, $base, $source_repo} + ($verdict[0] | {project, tag, version,
      files: ([{path: "Formula/\(.formula).rb", sha256}]
        + [.cask | values | {path: "Casks/\(.name).rb", sha256}])})' \
    > "$output/change/plan.json"
fi

cat "$output/verdict.json"
