#!/usr/bin/env bash
# Carries one checked change into the Homebrew tap, in four separate steps.
#
#   publish-homebrew.sh <open|wait|merge|verify> --change-dir <directory>
#
# The directory comes from check-homebrew.sh. Only `open` and `merge` need the
# token of the tap App in GH_TOKEN; `wait` and `verify` read public state. No
# code from the tap or a project runs here. Formula and cask reach the tap's main
# together and only through a pull request that the tap's own qualification has passed.
set -euo pipefail

fail() { printf '::error::AR220 %s\n' "$*" >&2; exit 1; }

step=${1:-}
[[ $# -eq 3 && "$2" == --change-dir && -d "$3" ]] \
  || fail 'usage: publish-homebrew.sh <open|wait|merge|verify> --change-dir <directory>'
change=$(cd -- "$3" && pwd -P)
readonly check='Formula qualification'

field() { jq -er --arg name "$1" '.[$name] | strings' "$change/plan.json" || fail "the plan carries no $1"; }
tap=$(field tap); branch=$(field branch); base=$(field base)
project=$(field project); version=$(field version); tag=$(field tag)
source_repo=$(field source_repo)
paths=()
while IFS=$'\t' read -r path sha256; do
  [[ "$path" =~ ^(Formula|Casks)/[a-z0-9][a-z0-9-]*\.rb$ ]] || fail "unexpected path '$path'"
  [[ "$(sha256sum "$change/$path" | cut -d' ' -f1)" == "$sha256" ]] \
    || fail "$path is not the one that was checked"
  paths+=("$path")
done < <(jq -er '.files[] | [.path, .sha256] | @tsv' "$change/plan.json")
((${#paths[@]} > 0)) || fail 'the plan carries no files'

opened() { cat "$change/$1" 2>/dev/null || fail "there is no $1, run open first"; }
# The newest run of the required check on one commit: "<status> <conclusion>".
qualification() {
  gh api "repos/$tap/commits/$1/check-runs?check_name=${check// /%20}&filter=latest" \
    --jq '.check_runs | map(select(.app.slug == "github-actions")) | max_by(.id)
          | if . == null then "absent none" else "\(.status) \(.conclusion // "none")" end'
}

case "$step" in
  open)
    reached=$(gh api installation/repositories --jq '[.repositories[].full_name] | sort | join(",")')
    [[ "$reached" == "$tap" ]] || fail "the token reaches '$reached' instead of exactly $tap"
    login='metaneutrons-homebrew[bot]'
    id=$(gh api "users/metaneutrons-homebrew%5Bbot%5D" --jq .id)
    work=$(mktemp -d)
    trap 'rm -rf -- "$work"' EXIT
    git clone --quiet --depth 1 --branch "$branch" "https://github.com/$tap.git" "$work/tap"
    [[ "$(git -C "$work/tap" rev-parse HEAD)" == "$base" ]] \
      || fail 'the tap has moved since the check; start the whole workflow again'
    for path in "${paths[@]}"; do
      mkdir -p "$work/tap/${path%/*}"
      install -m 0644 "$change/$path" "$work/tap/$path"
    done
    install -m 0644 "$change/README.md" "$work/tap/README.md"
    # This branch belongs to this workflow, so a retry may replace it.
    head_branch="release-hub/$project-$version"
    cd "$work/tap"
    git checkout --quiet -b "$head_branch"
    git add -- "${paths[@]}" README.md
    git -c user.name="$login" -c user.email="${id}+${login}@users.noreply.github.com" \
      -c commit.gpgsign=false commit --quiet -m "$project $version"
    git push --quiet --force "https://x-access-token:${GH_TOKEN}@github.com/$tap.git" "HEAD:refs/heads/$head_branch"
    git rev-parse HEAD > "$change/head"
    number=$(gh pr list --repo "$tap" --head "$head_branch" --state open --json number --jq '.[0].number // empty')
    if [[ -z "$number" ]]; then
      url=$(gh pr create --repo "$tap" --base "$branch" --head "$head_branch" --title "$project $version" \
        --body "Generated from the attested release $tag of $source_repo, published by ${GITHUB_REPOSITORY:-release-hub}.")
      number=${url##*/}
    fi
    [[ "$number" =~ ^[0-9]+$ ]] || fail 'no pull request number'
    printf '%s\n' "$number" > "$change/number"
    printf 'opened https://github.com/%s/pull/%s\n' "$tap" "$number"
    ;;
  wait)
    head=$(opened head)
    deadline=$((SECONDS + ${WAIT_SECONDS:-3000})); errors=0
    while :; do
      if state=$(qualification "$head"); then
        errors=0
        case "$state" in
          'completed success') printf '%s passed\n' "$check"; exit 0 ;;
          completed*) fail "$check ended with '${state#completed }'" ;;
        esac
      else
        errors=$((errors + 1))
        ((errors < 5)) || fail 'the API did not answer five times in a row'
      fi
      ((SECONDS < deadline)) || fail "$check is still '${state:-unknown}' after the time limit"
      sleep "${POLL_SECONDS:-30}"
    done
    ;;
  merge)
    head=$(opened head); number=$(opened number)
    # A tap requires the check through a ruleset or through branch protection.
    contexts=$(gh api "repos/$tap/rules/branches/$branch" --jq '[.[] | select(.type == "required_status_checks")
      | .parameters.required_status_checks[].context] | join(",")') || fail "cannot read the rules of $tap"
    if [[ ",$contexts," != *",$check,"* ]]; then
      contexts=$(gh api "repos/$tap/branches/$branch/protection" \
        --jq '[.required_status_checks.contexts[]] | join(",")') || contexts=''
    fi
    [[ ",$contexts," == *",$check,"* ]] || fail "'$check' is no longer required on $tap"
    [[ "$(qualification "$head")" == 'completed success' ]] || fail "'$check' has not passed on $head"
    # Merges only the commit that was qualified.
    gh pr merge "$number" --repo "$tap" --squash --delete-branch --match-head-commit "$head"
    ;;
  verify)
    # Byte for byte between two files; a substitution would drop the newline.
    for _ in 1 2 3 4 5 6; do
      missing=''
      for path in "${paths[@]}"; do
        gh api -H 'Accept: application/vnd.github.raw+json' \
          "repos/$tap/contents/$path?ref=$branch" > "$change/published.rb" || true
        cmp -s "$change/published.rb" "$change/$path" || missing=$path
      done
      if [[ -z "$missing" ]]; then
        printf '%s carries exactly the attested %s of %s\n' "$tap" "${paths[*]}" "$tag"
        exit 0
      fi
      sleep "${POLL_SECONDS:-10}"
    done
    fail "$tap does not carry the checked $missing"
    ;;
  *) fail "unknown step: $step" ;;
esac
