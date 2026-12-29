#!/usr/bin/env bash
# Contract of publish-homebrew.sh against a local tap and a stand-in for gh.
# No network, no credential.
set -euo pipefail
here=$(unset CDPATH; cd -- "$(dirname -- "$0")" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
die() { printf '::error::%s\n' "$1" >&2; exit 1; }

export HOME="$work/home" GIT_CONFIG_NOSYSTEM=1 GH_TOKEN=stand-in WORK="$work" POLL_SECONDS=0
mkdir -p "$HOME" "$work/bin" "$work/seed/Formula"
git config --global init.defaultBranch main
git config --global user.name t
git config --global user.email t@example.invalid
git init --quiet --bare "$work/tap.git"
git config --global "url.$work/tap.git.insteadOf" https://github.com/owner/homebrew-tap.git
git config --global --add "url.$work/tap.git.insteadOf" https://x-access-token:stand-in@github.com/owner/homebrew-tap.git
printf 'old\n' > "$work/seed/Formula/demo.rb"
printf 'readme\n' > "$work/seed/README.md"
git init --quiet "$work/seed"
git -C "$work/seed" add --all
git -C "$work/seed" commit --quiet -m seed
git -C "$work/seed" push --quiet "$work/tap.git" HEAD:main

# Answers only what the script asks; anything else fails the test.
cat > "$work/bin/gh" <<'GH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$WORK/calls"
case "$*" in
  'api installation/repositories '*) cat "$WORK/reached" ;;
  'api users/'*) echo 7 ;;
  'pr list '*) cat "$WORK/number" 2>/dev/null || true ;;
  'pr create '*) echo 12 > "$WORK/number"; echo https://github.com/owner/homebrew-tap/pull/12 ;;
  'api repos/owner/homebrew-tap/commits/'*) cat "$WORK/state" ;;
  'api repos/owner/homebrew-tap/branches/main/protection '*) cat "$WORK/contexts" ;;
  'pr merge 12 '*'--match-head-commit '*)
    call="$*"
    git -C "$WORK/tap.git" update-ref refs/heads/main "${call##* }" ;;
  'api -H Accept: application/vnd.github.raw+json repos/owner/homebrew-tap/contents/Formula/demo.rb?ref=main')
    git -C "$WORK/tap.git" show main:Formula/demo.rb ;;
  *) echo "unexpected call: $*" >&2; exit 9 ;;
esac
GH
chmod +x "$work/bin/gh"
PATH="$work/bin:$PATH"

base=$(git -C "$work/tap.git" rev-parse main)
mkdir "$work/change"
printf 'new\n' > "$work/change/formula.rb"
printf 'new readme\n' > "$work/change/README.md"
jq -n --arg base "$base" --arg sha "$(sha256sum "$work/change/formula.rb" | cut -d' ' -f1)" \
  '{tap: "owner/homebrew-tap", branch: "main", $base, source_repo: "owner/demo", project: "demo",
    tag: "v1.0.0", version: "1.0.0", formula: "demo", sha256: $sha}' > "$work/change/plan.json"
run() { "$here/publish-homebrew.sh" "$1" --change-dir "$work/change" >"$work/out" 2>&1; }
refused() { if run "$1"; then die "$3"; fi; grep -Fq "$2" "$work/out" || { cat "$work/out"; die "$3 (other reason)"; }; }
main() { git -C "$work/tap.git" rev-parse main; }

echo 'owner/homebrew-tap,owner/other' > "$work/reached"
refused open 'instead of exactly' 'a token with a wider reach was accepted'
echo owner/homebrew-tap > "$work/reached"
refused merge 'run open first' 'merge ran without a pull request'
run open || { cat "$work/out"; die 'open failed'; }
run open || { cat "$work/out"; die 'a repeated open must succeed'; }
[[ "$(grep -c '^pr create' "$work/calls")" == 1 ]] || die 'a repeated open created a second pull request'
[[ "$(main)" == "$base" ]] || die 'open changed main'

echo 'completed failure' > "$work/state"
refused wait "ended with 'failure'" 'a failed qualification was accepted'
echo 'in_progress none' > "$work/state"
WAIT_SECONDS=0 refused wait 'after the time limit' 'the wait has no end'
echo 'Formula qualification' > "$work/contexts"
refused merge 'has not passed' 'an unqualified commit was merged'
echo 'completed success' > "$work/state"
run wait || die 'a passed qualification was not recognised'
echo 'Something else' > "$work/contexts"
refused merge 'no longer required' 'an unprotected tap was accepted'
[[ "$(main)" == "$base" ]] || die 'a refused merge changed main'
refused verify 'does not carry' 'verify missed the old formula'

echo 'Other,Formula qualification' > "$work/contexts"
run merge || { cat "$work/out"; die 'merge failed'; }
run verify || die 'verify did not recognise the published formula'
[[ "$(git -C "$work/tap.git" diff --name-only "$base" main | tr '\n' ' ')" == 'Formula/demo.rb README.md ' ]] \
  || die 'something else changed in the tap'
refused open 'has moved' 'a stale check was published'
printf 'tampered\n' >> "$work/change/formula.rb"
refused open 'not the one that was checked' 'a changed formula was accepted'
printf 'publish-homebrew: all contracts hold\n'
