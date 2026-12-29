#!/usr/bin/env bash
# Checks what a project's release would change in the Homebrew tap, and writes
# nothing outside the given output directory.
#
#   check-homebrew.sh --project <name> --tag <tag> --output-dir <new directory>
#
# It needs a GH_TOKEN with public read access and no publication credential.
# The formula is compared, never evaluated. Afterwards the directory holds the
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
IFS=$'\t' read -r source_repo workflow formula tap branch <<< "$row"

mkdir -p "$output"
gh release view "$tag" -R "$source_repo" \
  --json tagName,isDraft,isPrerelease,assets > "$output/release.json" \
  || fail "cannot read release $tag of $source_repo"
gh release download "$tag" -R "$source_repo" --pattern "$formula.rb" \
  --output "$output/formula.rb" || fail "$tag carries no $formula.rb"

# An annotated tag resolves to a tag object; the commits endpoint peels it.
commit=$(gh api "repos/$source_repo/commits/refs/tags/$tag" --jq .sha) \
  || fail "cannot resolve $tag"
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || fail "$tag does not resolve to a commit"

# The anchor of trust: this file was built by this workflow, on a hosted
# runner, from exactly this tag and the commit it names today.
gh attestation verify "$output/formula.rb" --repo "$source_repo" \
  --signer-workflow "$source_repo/$workflow" --source-ref "refs/tags/$tag" \
  --source-digest "$commit" --deny-self-hosted-runners >/dev/null \
  || fail "the attestation of $formula.rb does not match $tag"

git clone --quiet --depth 1 --branch "$branch" "https://github.com/$tap.git" "$output/tap" \
  || fail "cannot read $tap"
target="$output/tap/Formula/$formula.rb"
"$tool" homebrew-check --channel "$channel" --project "$project" --tag "$tag" \
  --formula "$output/formula.rb" --tap-formula "$target" \
  < "$output/release.json" > "$output/verdict.json" || fail 'the formula was refused'

# The tap requires its README to be generated from the formulas.
install -m 0644 "$output/formula.rb" "$target"
(cd "$output/tap" && scripts/generate-readme.sh README.md) \
  || fail 'the tap cannot generate its README'
base=$(git -C "$output/tap" rev-parse HEAD)
git -C "$output/tap" add --all
git -C "$output/tap" diff --cached --name-only > "$output/changed"
git -C "$output/tap" diff --cached > "$output/tap.diff"

action=$(jq -r .action "$output/verdict.json")
if [[ "$action" == unchanged ]]; then
  [[ ! -s "$output/changed" ]] || fail 'the formula is unchanged, but the tap would change'
else
  # Nothing but the formula and the generated README may ever change.
  while IFS= read -r path; do
    [[ "$path" == "Formula/$formula.rb" || "$path" == README.md ]] \
      || fail "unexpected change to $path"
  done < "$output/changed"
  grep -Fxq "Formula/$formula.rb" "$output/changed" || fail 'the formula would not change'
  mkdir "$output/change"
  cp "$target" "$output/change/formula.rb"
  cp "$output/tap/README.md" "$output/change/README.md"
  jq -n --arg tap "$tap" --arg branch "$branch" --arg base "$base" \
    --arg source_repo "$source_repo" --slurpfile verdict "$output/verdict.json" \
    '{$tap, $branch, $base, $source_repo} + ($verdict[0] | {project, tag, version, formula, sha256})' \
    > "$output/change/plan.json"
fi

cat "$output/verdict.json"
