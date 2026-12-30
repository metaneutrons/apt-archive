#!/usr/bin/env bash
# Carries a change prepared by check-sparkle.sh to the update site.
#
#   publish-sparkle.sh preflight --change-dir <directory>   reads the bucket only
#   publish-sparkle.sh archive   --change-dir <directory>   makes the app available
#   publish-sparkle.sh feed      --change-dir <directory>   announces it
#   publish-sparkle.sh verify    --change-dir <directory>   needs no credential
#
# The app of a public release is downloaded from there, and nothing is uploaded.
# Only an app that nobody can download there is copied to the site.
#
# All but `verify`, and `archive` for a public release, need R2_ACCESS_KEY_ID
# and R2_SECRET_ACCESS_KEY. Installed apps only follow the feed, so nobody
# notices the archive before `feed` runs.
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
hosting=$(field hosting); archive_url=$(field archive_url)
[[ "$project" =~ ^[a-z0-9][a-z0-9-]{1,63}$ ]] || fail 'the project name is malformed'
[[ "$archive" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*\.zip$ ]] || fail 'the archive name is malformed'
[[ -z "$base" || "$base" =~ ^[0-9a-f]{64}$ ]] || fail 'the base digest is malformed'
[[ "$base_url" =~ ^https://[a-z0-9.-]+$ ]] || fail 'the site address is malformed'
[[ "$bucket" =~ ^[a-z0-9-]+$ && "$account_id" =~ ^[0-9a-f]{32}$ ]] || fail 'the bucket is malformed'
case "$hosting" in
  release) [[ "$archive_url" =~ ^https://github\.com/[A-Za-z0-9._-]+/[A-Za-z0-9._-]+/releases/download/[a-z0-9.-]+/"$archive"$ ]] ;;
  site)    [[ "$archive_url" == "$base_url/$project/$archive" ]] ;;
  *) false ;;
esac || fail 'the download address is malformed'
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

# Waits until an address serves exactly this file, as an installed app sees it.
# GitHub redirects to its download host.
serves() {
  local attempt
  for attempt in {1..12}; do
    if curl --fail --silent --show-error --location --max-time 120 \
         --proto '=https' --proto-redir '=https' --output "$work/public" "$1" && cmp -s "$work/public" "$2"; then
      return 0
    fi
    ((attempt == 12)) || sleep "${POLL_SECONDS:-5}"
  done
  return 1
}

if [[ "$step" != verify && "$step:$hosting" != archive:release ]]; then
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
    if [[ "$hosting" == release ]]; then
      serves "$archive_url" "$change/archive.zip" || fail "the release does not serve $archive"
      printf 'the public release serves %s; nothing to upload\n' "$archive"
      exit 0
    fi
    etag=$(fetch "$project/$archive" "$work/archive")
    if [[ -n "$etag" ]]; then
      cmp -s "$work/archive" "$change/archive.zip" || fail "$archive exists with other content"
      printf 'the bucket already holds %s\n' "$archive"
    else
      r2 put-object --bucket "$bucket" --key "$project/$archive" --body "$change/archive.zip" \
        --content-type application/zip --cache-control 'public, max-age=31536000, immutable' \
        --if-none-match '*' >/dev/null || fail "cannot upload $archive"
    fi
    serves "$archive_url" "$change/archive.zip" || fail "$archive_url does not serve the checked file"
    ;;
  feed)
    serves "$archive_url" "$change/archive.zip" || fail "$archive_url does not serve the checked file"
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
    serves "$base_url/$project/appcast.xml" "$change/appcast.xml" || fail "the site does not announce $project $version"
    serves "$archive_url" "$change/archive.zip" || fail "$archive_url does not serve the checked file"
    printf 'installed apps get exactly the checked files of %s %s\n' "$project" "$version"
    ;;
  *) fail "unknown step: $step" ;;
esac
