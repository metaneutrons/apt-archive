#!/usr/bin/env bash
# Carries a change prepared by check-aur.sh into the AUR.
#
#   publish-aur.sh push   --change-dir <directory>   needs AUR_SSH_PRIVATE_KEY
#   publish-aur.sh verify --change-dir <directory>   needs no credential
#
# A push is public at once and cannot be taken back, so `push` refuses to run
# when the AUR moved since the check. Repeating it after a success is harmless.
set -euo pipefail

fail() { printf '::error::AR250 %s\n' "$*" >&2; exit 1; }

step=${1:-}
[[ $# -eq 3 && "$2" == --change-dir && -n "$3" ]] || fail 'usage: <push|verify> --change-dir <directory>'
change=$(unset CDPATH; cd -- "$3" && pwd -P) || fail 'the change directory is missing'
root=$(unset CDPATH; cd -- "$(dirname -- "$0")/.." && pwd -P)

field() { jq -er --arg name "$1" '.[$name] | strings' "$change/plan.json" || fail "plan.json lacks $1"; }
package=$(field package); version=$(field version); base=$(field base)
[[ "$package" =~ ^[a-z0-9][a-z0-9-]{1,63}$ ]] || fail 'the package name is malformed'
[[ "$version" =~ ^([0-9]+\.[0-9]+\.[0-9]+|[0-9]{8})-[0-9]+$ ]] || fail 'the version is malformed'
[[ -z "$base" || "$base" =~ ^[0-9a-f]{40}$ ]] || fail 'the base commit is malformed'
for name in PKGBUILD SRCINFO; do
  want=$(field "$(tr '[:upper:]' '[:lower:]' <<< "$name")_sha256")
  [[ "$(sha256sum "$change/$name" | cut -d' ' -f1)" == "$want" ]] \
    || fail "$name is not the checked file"
done

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

carries_change() {
  cmp -s "$1/PKGBUILD" "$change/PKGBUILD" && cmp -s "$1/.SRCINFO" "$change/SRCINFO"
}

case "$step" in
  push)
    [[ -n "${AUR_SSH_PRIVATE_KEY:-}" ]] || fail 'AUR_SSH_PRIVATE_KEY is not set'
    (umask 077; printf '%s\n' "$AUR_SSH_PRIVATE_KEY" > "$work/key")
    unset AUR_SSH_PRIVATE_KEY
    export GIT_SSH_COMMAND="ssh -F /dev/null -i '$work/key' -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=20 -o StrictHostKeyChecking=yes -o UserKnownHostsFile='$root/channels/aur.known_hosts'"
    git -c init.defaultBranch=master clone --quiet \
      "ssh://aur@aur.archlinux.org/$package.git" "$work/aur" || fail "cannot read $package"
    cd "$work/aur"
    head=$(git rev-parse --verify --quiet HEAD || true)
    if [[ -n "$head" ]] && carries_change .; then
      printf 'the AUR already carries %s %s\n' "$package" "$version"
      exit 0
    fi
    [[ "$head" == "$base" ]] || fail 'the AUR changed since the check; run it again'
    install -m 0644 "$change/PKGBUILD" PKGBUILD
    install -m 0644 "$change/SRCINFO" .SRCINFO
    git add PKGBUILD .SRCINFO
    git -c user.name='release-hub' -c user.email='fabian@schmieder.eu' \
      commit --quiet -m "$package $version"
    git push --quiet origin HEAD:master || fail "the AUR refused $package $version"
    printf 'pushed %s %s\n' "$package" "$version"
    ;;
  verify)
    # The repository is what gets built, the RPC answer is what AUR helpers
    # compare with the installed version. Both lag behind a push, the RPC answer
    # by more than five minutes at times, hence twenty.
    for attempt in {1..80}; do
      rm -rf -- "$work/aur"
      if git clone --quiet --depth 1 "https://aur.archlinux.org/$package.git" "$work/aur" \
        && carries_change "$work/aur" \
        && listed=$(curl -fsS --max-time 20 \
             "https://aur.archlinux.org/rpc/v5/info?arg%5B%5D=$package" \
             | jq -r '.results[0].Version // ""') \
        && [[ "$listed" == "$version" ]]; then
        printf 'the AUR serves exactly the attested files of %s %s\n' "$package" "$version"
        exit 0
      fi
      ((attempt == 80)) || sleep "${POLL_SECONDS:-15}"
    done
    fail "the AUR does not serve $package $version"
    ;;
  *) fail "unknown step: $step" ;;
esac
