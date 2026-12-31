#!/usr/bin/env bash
# Contract of publish-aur.sh against a local repository and a stand-in for
# curl. No network, no real key.
set -euo pipefail
here=$(unset CDPATH; cd -- "$(dirname -- "$0")" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
die() { printf '::error::%s\n' "$1" >&2; exit 1; }

export HOME="$work/home" GIT_CONFIG_NOSYSTEM=1 WORK="$work" POLL_SECONDS=0
export AUR_SSH_PRIVATE_KEY=stand-in
mkdir -p "$HOME" "$work/bin" "$work/seed" "$work/change"
aur="$work/aur.git"
git init --quiet --bare --initial-branch=master "$aur"
git config --global "url.$aur.insteadOf" https://aur.archlinux.org/demo-bin.git
git config --global --add "url.$aur.insteadOf" ssh://aur@aur.archlinux.org/demo-bin.git
cat > "$work/bin/curl" <<'CURL'
#!/usr/bin/env bash
cat "$WORK/rpc"
CURL
chmod +x "$work/bin/curl"
PATH="$work/bin:$PATH"

sha() { sha256sum "$1" | cut -d' ' -f1; }
plan() {
  jq -n --arg base "$1" --arg p "$(sha "$work/change/PKGBUILD")" --arg s "$(sha "$work/change/SRCINFO")" \
    --arg v "${2:-1.0.0-1}" \
    '{$base, project: "demo", tag: "v1.0.0", package: "demo-bin", version: $v,
      pkgbuild_sha256: $p, srcinfo_sha256: $s}' > "$work/change/plan.json"
}
listed() { jq -n --arg v "$1" '{results: [{Version: $v}]}' > "$work/rpc"; }
run() { "$here/publish-aur.sh" "$1" --change-dir "$work/change" > "$work/out" 2>&1; }
passes() { run "$1" || { cat "$work/out"; die "$2"; }; }
refused() { if run "$1"; then die "$3"; fi; grep -Fq "$2" "$work/out" || { cat "$work/out"; die "$3 (other reason)"; }; }
head() { git -C "$aur" rev-parse --verify --quiet master || true; }

printf 'new\n' > "$work/change/PKGBUILD"
printf 'new info\n' > "$work/change/SRCINFO"

# A package the AUR does not have yet.
plan ''
passes push 'a first publication failed'
first=$(head)
[[ "$(git -C "$aur" ls-tree --name-only master | tr '\n' ' ')" == '.SRCINFO PKGBUILD ' ]] \
  || die 'the AUR holds other files than the two checked ones'
git -C "$aur" show master:PKGBUILD | cmp -s - "$work/change/PKGBUILD" || die 'PKGBUILD differs'
passes push 'a repetition failed'
[[ "$(head)" == "$first" ]] || die 'a repetition made another commit'

# An update, once with a stale and once with the current base.
printf 'newer\n' > "$work/change/PKGBUILD"
plan "$(printf '0%.0s' {1..40})"
refused push 'changed since the check' 'a stale check was published'
[[ "$(head)" == "$first" ]] || die 'a refused push changed the AUR'
plan "$first"
passes push 'an update failed'
[[ "$(git -C "$aur" rev-parse master^)" == "$first" ]] || die 'the update dropped the history'

listed 1.0.0-1
passes verify 'the published package was not recognised'
# A dated release: pkgver is the date, pkgrel the revision.
plan "$first" 20260529-4
listed 20260529-4
passes verify 'a dated version was refused'
for version in 20260529 20260529-r4 2026-4 '1.0.0-1 x'; do
  plan "$first" "$version"
  refused verify 'the version is malformed' "the version '$version' was accepted"
done
plan "$first"
listed 0.9.0-1
refused verify 'does not serve' 'a stale RPC answer was accepted'
listed 1.0.0-1
printf 'other\n' > "$work/change/PKGBUILD"
refused push 'is not the checked file' 'a file other than the checked one was accepted'
plan "$(head)"
refused verify 'does not serve' 'foreign content was accepted'
AUR_SSH_PRIVATE_KEY='' refused push 'is not set' 'a push without a key was attempted'
echo 'publish-aur: all contracts hold'
