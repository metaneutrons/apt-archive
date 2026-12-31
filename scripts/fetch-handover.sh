#!/usr/bin/env bash
# Takes a release out of the inbox. It only copies; nothing is trusted before
# check-sparkle.sh has checked the signed statement.
#
#   fetch-handover.sh --account <id> --bucket <name> --project <name> --tag <tag> \
#     --archive <file> --output-dir <new directory>
#
# Needs R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY with read access to the inbox.
set -euo pipefail

fail() { printf '::error::AR351 %s\n' "$*" >&2; exit 1; }

account_id=''; bucket=''; project=''; tag=''; archive=''; output=''
while (($#)); do
  [[ $# -ge 2 && -n "$2" ]] || fail "$1 requires a value"
  case "$1" in
    --account)    account_id=$2 ;;
    --bucket)     bucket=$2 ;;
    --project)    project=$2 ;;
    --tag)        tag=$2 ;;
    --archive)    archive=$2 ;;
    --output-dir) output=$2 ;;
    *) fail "unknown argument: $1" ;;
  esac
  shift 2
done
[[ "$account_id" =~ ^[0-9a-f]{32}$ && "$bucket" =~ ^[a-z0-9-]+$ ]] || fail 'the inbox is malformed'
[[ "$project" =~ ^[a-z0-9][a-z0-9-]{1,63}$ && "$tag" =~ ^[a-z0-9][a-z0-9.-]*$ ]] || fail 'the request is malformed'
[[ "$archive" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || fail 'the archive name is malformed'
[[ -n "$output" && ! -e "$output" && ! -L "$output" ]] || fail 'output-dir must be a new path'

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
# shellcheck source=scripts/r2.sh
. "$(dirname -- "$0")/r2.sh"
r2_credential

mkdir -p "$output"
# The signature is handed over last, so asking for it first tells an unfinished
# handover from a complete one.
for name in handover.json.sig handover.json "$archive.edsig" "$archive"; do
  etag=$(fetch "$project/$tag/$name" "$output/$name")
  [[ -n "$etag" ]] || fail "the inbox holds no $name of $project $tag"
done
printf 'took %s %s out of the inbox\n' "$project" "$tag"
