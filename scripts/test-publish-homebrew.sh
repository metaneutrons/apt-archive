#!/usr/bin/env bash
# Contract of publish-homebrew.sh against a local tap and a stand-in for gh.
# No network, no credential.
set -euo pipefail
here=$(unset CDPATH; cd -- "$(dirname -- "$0")" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
die() { printf '::error::%s\n' "$1" >&2; exit 1; }

export HOME="$work/home" GIT_CONFIG_NOSYSTEM=1 GH_TOKEN=stand-in WORK="$work" POLL_SECONDS=0
mkdir -p "$HOME" "$work/bin" "$work/seed/Formula" "$work/seed/Casks"
git config --global init.defaultBranch main
git config --global user.name t
git config --global user.email t@example.invalid
git init --quiet --bare "$work/tap.git"
git config --global "url.$work/tap.git.insteadOf" https://github.com/owner/homebrew-tap.git
git config --global --add "url.$work/tap.git.insteadOf" https://x-access-token:stand-in@github.com/owner/homebrew-tap.git
printf 'old\n' > "$work/seed/Formula/demo.rb"
printf 'old app\n' > "$work/seed/Casks/demo-app.rb"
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
  'api repos/owner/homebrew-tap/rules/branches/main '*) cat "$WORK/rules" ;;
  'api repos/owner/homebrew-tap/branches/main/protection '*) cat "$WORK/contexts" 2>/dev/null ;;
  'pr merge 12 '*'--match-head-commit '*)
    call="$*"
    git -C "$WORK/tap.git" update-ref refs/heads/main "${call##* }" ;;
  'api -H Accept: application/vnd.github.raw+json repos/owner/homebrew-tap/contents/'*'?ref=main')
    call="$*"; path=${call##*/contents/}
    git -C "$WORK/tap.git" show "main:${path%\?ref=main}" ;;
  *) echo "unexpected call: $*" >&2; exit 9 ;;
esac
GH
chmod +x "$work/bin/gh"
PATH="$work/bin:$PATH"

base=$(git -C "$work/tap.git" rev-parse main)
mkdir -p "$work/change/Formula" "$work/change/Casks"
printf 'new\n' > "$work/change/Formula/demo.rb"
printf 'new app\n' > "$work/change/Casks/demo-app.rb"
sha() { sha256sum "$work/change/$1" | cut -d' ' -f1; }
printf 'new readme\n' > "$work/change/README.md"
jq -n --arg base "$base" --arg formula "$(sha Formula/demo.rb)" --arg cask "$(sha Casks/demo-app.rb)" \
  '{tap: "owner/homebrew-tap", branch: "main", $base, source_repo: "owner/demo", project: "demo",
    tag: "v1.0.0", version: "1.0.0", files: [{path: "Formula/demo.rb", sha256: $formula},
      {path: "Casks/demo-app.rb", sha256: $cask}]}' > "$work/change/plan.json"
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
echo '' > "$work/rules"
echo 'Formula qualification' > "$work/contexts"
refused merge 'has not passed' 'an unqualified commit was merged'
echo 'completed success' > "$work/state"
run wait || die 'a passed qualification was not recognised'
echo 'Something else' > "$work/contexts"
refused merge 'no longer required' 'an unprotected tap was accepted'
rm "$work/contexts"
refused merge 'no longer required' 'a tap without any protection was accepted'
echo 'completed failure' > "$work/state"; echo 'Formula qualification' > "$work/rules"
refused merge 'has not passed' 'a ruleset was taken for a passed qualification'
echo 'completed success' > "$work/state"; rm "$work/rules"
refused merge 'cannot read the rules' 'unreadable rules counted as protection'
echo '' > "$work/rules"
[[ "$(main)" == "$base" ]] || die 'a refused merge changed main'
refused verify 'does not carry' 'verify missed the old files'

echo 'Other,Formula qualification' > "$work/contexts"
run merge || { cat "$work/out"; die 'merge failed'; }
run verify || die 'verify did not recognise the published files'
published=$(main)
git -C "$work/seed" fetch --quiet "$work/tap.git" main
git -C "$work/seed" checkout --quiet -B half FETCH_HEAD
printf 'old app\n' > "$work/seed/Casks/demo-app.rb"
git -C "$work/seed" commit --quiet -am half
git -C "$work/seed" push --quiet --force "$work/tap.git" HEAD:main
refused verify 'does not carry the checked Casks/demo-app.rb' 'a stale cask was not noticed'
git -C "$work/tap.git" update-ref refs/heads/main "$published"
[[ "$(git -C "$work/tap.git" diff --name-only "$base" main | tr '\n' ' ')" == 'Casks/demo-app.rb Formula/demo.rb README.md ' ]] \
  || die 'something else changed in the tap'
refused open 'has moved' 'a stale check was published'
cp "$work/change/Casks/demo-app.rb" "$work/cask"
printf 'tampered\n' >> "$work/change/Casks/demo-app.rb"
refused open 'Casks/demo-app.rb is not the one that was checked' 'a changed cask was accepted'
cp "$work/cask" "$work/change/Casks/demo-app.rb"
cp "$work/change/plan.json" "$work/plan"
jq '.files[1].path = "Casks/../scripts/x.rb"' "$work/plan" > "$work/change/plan.json"
refused open 'unexpected path' 'a path outside Formula and Casks was accepted'
jq '.files = []' "$work/plan" > "$work/change/plan.json"
refused open 'carries no files' 'an empty plan was accepted'
cp "$work/plan" "$work/change/plan.json"
printf 'tampered\n' >> "$work/change/Formula/demo.rb"
refused open 'Formula/demo.rb is not the one that was checked' 'a changed formula was accepted'
printf 'publish-homebrew: all contracts hold\n'
