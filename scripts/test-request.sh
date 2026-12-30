#!/usr/bin/env bash
# Contract of request/request.sh with a stand-in for gh. No network, no key.
set -euo pipefail
root=$(unset CDPATH; cd -- "$(dirname -- "$0")/.." && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
die() { printf '::error::%s\n' "$1" >&2; cat "$work/out" >&2; exit 1; }

mkdir "$work/bin"
cat > "$work/bin/gh" <<'GH'
#!/usr/bin/env bash
printf '%s %s\n' "$GH_TOKEN" "$*" >> "$WORK/calls"
case "$*" in
  *dispatches*) cat "$WORK/run" ;;
  *) state=$(head -n 1 "$WORK/states"); sed -i.bak 1d "$WORK/states"
     [[ -n "$state" && "$state" != unreadable ]] || exit 1; printf '%s\n' "$state" ;;
esac
GH
chmod +x "$work/bin/gh"
export WORK="$work" PATH="$work/bin:$PATH" POLL_SECONDS=0
export DISPATCH_TOKEN=dispatch GH_TOKEN=read PROJECT=demo TAG=v1.0.0 DOMAIN=example.org

request() { : > "$work/calls"; printf '%s\n' "${@:2}" > "$work/states"; CHANNEL=$1 "$root/request/request.sh" > "$work/out" 2>&1; }
called() { grep -Fq -- "$1" "$work/calls" || die "missing call: $1"; }

echo 42 > "$work/run"
request homebrew 'queued ' unreadable 'in_progress ' 'completed success' || die 'a successful run was refused'
called 'dispatch api -X POST repos/metaneutrons/release-hub/actions/workflows/publish-homebrew.yml/dispatches'
called 'inputs[tag]=v1.0.0'
called 'read api repos/metaneutrons/release-hub/actions/runs/42'
request apt 'completed success' || die 'a successful archive run was refused'
called 'workflows/publish.yml/dispatches'
called 'inputs[domain]=example.org'
! grep -Fq 'inputs[tag]' "$work/calls" || die 'the archive takes no tag'

request registry 'completed success' || die 'a successful registry run was refused'
called 'workflows/publish-registry.yml/dispatches'

request crates 'completed success' || die 'a successful check was refused'
called 'workflows/check-crates.yml/dispatches'
called 'inputs[tag]=v1.0.0'

if request aur 'completed failure'; then die 'a failed run counted as published'; fi
if request aur 'completed skipped'; then die 'a skipped run counted as published'; fi
if request aur; then die 'an unreadable run counted as published'; fi
if request other; then die 'an unknown channel was accepted'; fi
[[ ! -s "$work/calls" ]] || die 'an unknown channel reached the hub'
echo null > "$work/run"
if request aur 'completed success'; then die 'a request without a run was accepted'; fi
echo 'request: all contracts hold'
