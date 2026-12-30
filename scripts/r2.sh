#!/usr/bin/env bash
# Bucket access for the publish scripts, which source this file. They define
# fail, work, bucket and account_id first.
# shellcheck disable=SC2154

# The CLI reads the credential from the environment; it is never printed.
r2_credential() {
  [[ -n "${R2_ACCESS_KEY_ID:-}" && -n "${R2_SECRET_ACCESS_KEY:-}" ]] || fail 'the R2 credential is not set'
  export AWS_ACCESS_KEY_ID="$R2_ACCESS_KEY_ID" AWS_SECRET_ACCESS_KEY="$R2_SECRET_ACCESS_KEY"
  export AWS_DEFAULT_REGION=auto AWS_EC2_METADATA_DISABLED=true
  export AWS_REQUEST_CHECKSUM_CALCULATION=when_required
}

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

# Waits until an address serves exactly this file, as a user sees it.
# GitHub redirects to its download host.
serves() {
  local attempt
  for attempt in {1..24}; do
    if curl --fail --silent --show-error --location --max-time 120 \
         --proto '=https' --proto-redir '=https' --output "$work/public" "$1" && cmp -s "$work/public" "$2"; then
      return 0
    fi
    ((attempt == 24)) || sleep "${POLL_SECONDS:-5}"
  done
  return 1
}
