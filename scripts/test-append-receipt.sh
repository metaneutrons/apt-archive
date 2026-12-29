#!/usr/bin/env bash
# Contract of append-receipt.sh against a local ledger. No network.
set -euo pipefail
here=$(unset CDPATH; cd -- "$(dirname -- "$0")" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
die() { printf '::error::%s\n' "$1" >&2; exit 1; }

git init --quiet --bare --initial-branch=main "$work/ledger.git"
git init --quiet --initial-branch=main "$work/seed"
git -C "$work/seed" -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false \
  -c core.hooksPath=/dev/null commit --quiet --allow-empty -m seed
git -C "$work/seed" push --quiet "$work/ledger.git" HEAD:main

receipt() { printf '{"schema_version":1,"domain":"d","project":"%s","result":"success"}\n' "$1" > "$2"; }
append() { "$here/append-receipt.sh" --remote "$work/ledger.git" --receipt "$1" --path "$2"; }
count() { git -C "$work/ledger.git" ls-tree -r --name-only main | wc -l | tr -d ' '; }

receipt one "$work/1.json"
receipt two "$work/2.json"
append "$work/1.json" receipts/apt/d/2026/1-1.json >/dev/null
append "$work/1.json" receipts/apt/d/2026/1-1.json >/dev/null || die 'an identical retry must succeed'
[[ "$(count)" == 1 ]] || die 'an identical retry must not add a file'
if append "$work/2.json" receipts/apt/d/2026/1-1.json 2>/dev/null; then die 'a receipt was overwritten'; fi
if append "$work/1.json" ../outside.json 2>/dev/null; then die 'a path left the ledger'; fi
printf '{}\n' > "$work/bad.json"
if append "$work/bad.json" receipts/apt/d/2026/9-1.json 2>/dev/null; then die 'a foreign document was accepted'; fi

pids=()
for n in 2 3 4; do append "$work/1.json" "receipts/apt/d/2026/$n-1.json" >/dev/null 2>&1 & pids+=("$!"); done
for pid in "${pids[@]}"; do wait "$pid" || die 'a concurrent append failed'; done
[[ "$(count)" == 4 ]] || die "expected 4 receipts, found $(count)"
printf 'append-receipt: all contracts hold\n'
