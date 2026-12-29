#!/usr/bin/env bash
# Carries a change prepared by check-sparkle.sh to the update site.
#
#   publish-sparkle.sh preflight --change-dir <directory>   reads the bucket only
#   publish-sparkle.sh archive   --change-dir <directory>   uploads the app
#   publish-sparkle.sh feed      --change-dir <directory>   announces it
#   publish-sparkle.sh verify    --change-dir <directory>   needs no credential
#
# All but `verify` need R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY. Installed
# apps only follow the feed, so nobody notices the archive before `feed` runs.
# Repeating any step after a success is harmless.
set -euo pipefail

fail() { printf '::error::AR280 %s\n' "$*" >&2; exit 1; }

step=${1:-}
[[ $# -eq 3 && "$2" == --change-dir && -n "$3" ]] \
  || fail 'usage: <preflight|archive|feed|verify> --change-dir <directory>'
change=$(unset CDPATH; cd -- "$3" && pwd -P) || fail 'the change directory is missing'

field() { jq -er --arg name "$1" '.[$name] | strings' "$change/plan.json" || fail "plan.json lacks $1"; }
sha() { sha256sum "$1" | cut -d' ' -f1; }
project=$(field project); version=$(field version); archive=$(field archive)
base=$(field base); base_url=$(field base_url); bucket=$(field bucket); account_id=$(field account_id)
[[ "$project" =~ ^[a-z0-9][a-z0-9-]{1,63}$ ]] || fail 'the project name is malformed'
[[ "$archive" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*\.zip$ ]] || fail 'the archive name is malformed'
[[ -z "$base" || "$base" =~ ^[0-9a-f]{64}$ ]] || fail 'the base digest is malformed'
[[ "$base_url" =~ ^https://[a-z0-9.-]+$ ]] || fail 'the site address is malformed'
[[ "$bucket" =~ ^[a-z0-9-]+$ && "$account_id" =~ ^[0-9a-f]{32}$ ]] || fail 'the bucket is malformed'
[[ "$(sha "$change/archive.zip")" == "$(field sha256)" ]] || fail 'the archive is not the checked file'
[[ "$(sha "$change/appcast.xml")" == "$(field feed_sha256)" ]] || fail 'the feed is not the checked file'

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

r2() { aws s3api --endpoint-url "https://$account_id.r2.cloudflarestorage.com" "$@"; }

# Fetches an object into a file and prints its ETag; prints nothing if the
# object is missing. Every other error ends the run.
fetch() {
  local answer
  if answer=$(r2 get-object --bucket "$bucket" --key "$1" --output json "$2" 2> "$work/error"); then
    jq -er .ETag <<< "$answer"
  else
    grep -Fq NoSuchKey "$work/error" || { cat "$work/error" >&2; fail "cannot read $1"; }
  fi
}

# Waits until the site serves exactly this file, as an installed app sees it.
serves() {
  local attempt
  for attempt in {1..12}; do
    if curl --fail --silent --show-error --max-time 120 --proto '=https' \
         --output "$work/public" "$base_url/$project/$1" && cmp -s "$work/public" "$2"; then
      return 0
    fi
    ((attempt == 12)) || sleep "${POLL_SECONDS:-5}"
  done
  return 1
}

if [[ "$step" != verify ]]; then
  [[ -n "${R2_ACCESS_KEY_ID:-}" && -n "${R2_SECRET_ACCESS_KEY:-}" ]] || fail 'the R2 credential is not set'
  # The CLI reads them from the environment; they are never printed.
  export AWS_ACCESS_KEY_ID="$R2_ACCESS_KEY_ID" AWS_SECRET_ACCESS_KEY="$R2_SECRET_ACCESS_KEY"
  export AWS_DEFAULT_REGION=auto AWS_EC2_METADATA_DISABLED=true
  export AWS_REQUEST_CHECKSUM_CALCULATION=when_required
fi

case "$step" in
  preflight)
    r2 head-bucket --bucket "$bucket" >/dev/null || fail "cannot reach bucket $bucket"
    ;;
  archive)
    etag=$(fetch "$project/$archive" "$work/archive")
    if [[ -n "$etag" ]]; then
      cmp -s "$work/archive" "$change/archive.zip" || fail "$archive exists with other content"
      printf 'the bucket already holds %s\n' "$archive"
    else
      r2 put-object --bucket "$bucket" --key "$project/$archive" --body "$change/archive.zip" \
        --content-type application/zip --cache-control 'public, max-age=31536000, immutable' \
        --if-none-match '*' >/dev/null || fail "cannot upload $archive"
    fi
    serves "$archive" "$change/archive.zip" || fail "the site does not serve $archive"
    ;;
  feed)
    serves "$archive" "$change/archive.zip" || fail "the site does not serve $archive"
    etag=$(fetch "$project/appcast.xml" "$work/feed")
    if [[ -n "$etag" ]] && cmp -s "$work/feed" "$change/appcast.xml"; then
      printf 'the feed already announces %s %s\n' "$project" "$version"
      exit 0
    fi
    now=''; condition=(--if-none-match '*')
    if [[ -n "$etag" ]]; then now=$(sha "$work/feed"); condition=(--if-match "$etag"); fi
    [[ "$now" == "$base" ]] || fail 'the feed changed since the check; run it again'
    r2 put-object --bucket "$bucket" --key "$project/appcast.xml" --body "$change/appcast.xml" \
      --content-type 'application/xml; charset=utf-8' --cache-control no-cache \
      "${condition[@]}" >/dev/null || fail 'cannot upload the feed'
    printf 'announced %s %s\n' "$project" "$version"
    ;;
  verify)
    serves appcast.xml "$change/appcast.xml" || fail "the site does not announce $project $version"
    serves "$archive" "$change/archive.zip" || fail "the site does not serve $archive"
    printf 'the site serves exactly the checked files of %s %s\n' "$project" "$version"
    ;;
  *) fail "unknown step: $step" ;;
esac
