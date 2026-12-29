#!/usr/bin/env bash
# Append one receipt to the ledger. Existing receipts are never touched.
set -euo pipefail

fail() { printf '::error::AR190 %s\n' "$1" >&2; exit 1; }

receipt='' remote='' path='' key=''
while [[ $# -gt 0 ]]; do
  [[ $# -ge 2 ]] || fail "missing value for $1"
  case "$1" in
    --receipt) receipt=$2 ;;
    --remote) remote=$2 ;;
    --path) path=$2 ;;
    --key-file) key=$2 ;;
    *) fail "unknown argument $1" ;;
  esac
  shift 2
done
[[ -s "$receipt" ]] || fail 'the receipt is missing or empty'
[[ -n "$remote" ]] || fail '--remote is required'
[[ "$path" =~ ^receipts/[a-z0-9.-]+/[a-z0-9.-]+/[0-9]{4}/[0-9]+-[0-9]+\.json$ ]] \
  || fail "unsafe ledger path '$path'"
jq -e 'type == "object" and .schema_version == 1' "$receipt" >/dev/null \
  || fail 'the receipt is not a version 1 receipt'

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
if [[ -n "$key" ]]; then
  [[ -s "$key" ]] || fail 'the ledger key is missing or empty'
  # GitHub's published host key (gh api meta), so the first contact is not
  # taken on trust.
  printf 'github.com %s\n' \
    'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl' \
    > "$work/known_hosts"
  export GIT_SSH_COMMAND="ssh -i '$key' -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile='$work/known_hosts' -o ConnectTimeout=20"
fi

# Two domains publish independently and may append at the same moment. Each
# attempt starts from the current ledger, and a push never forces.
for attempt in 1 2 3 4 5; do
  rm -rf -- "$work/ledger"
  git clone --quiet --depth 1 --branch main "$remote" "$work/ledger" \
    || fail 'cannot read the ledger'
  target="$work/ledger/$path"
  if [[ -e "$target" ]]; then
    cmp -s "$receipt" "$target" || fail "a different receipt already exists at $path"
    printf 'the ledger already carries %s\n' "$path"
    exit 0
  fi
  mkdir -p "$(dirname "$target")"
  install -m 0644 "$receipt" "$target"
  git -C "$work/ledger" add -- "$path"
  subject=$(jq -r '"receipt: \(.domain) \(.project // "re-sign") \(.result)"' "$receipt")
  git -C "$work/ledger" -c user.name='apt-archive' \
    -c user.email='apt-archive@users.noreply.github.com' \
    -c commit.gpgsign=false -c core.hooksPath=/dev/null \
    commit --quiet -m "$subject"
  if git -C "$work/ledger" push --quiet origin HEAD:main; then
    printf 'appended %s\n' "$path"
    exit 0
  fi
  printf 'push %s was refused, starting again from the current ledger\n' "$attempt" >&2
  sleep "$attempt"
done
fail 'the ledger refused five pushes'
