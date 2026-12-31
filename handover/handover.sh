#!/usr/bin/env bash
# Hands a finished release over to release-hub. Reads PROJECT, TAG, COMMIT,
# FILES, R2_ACCOUNT_ID, R2_BUCKET, HANDOVER_KEY, R2_ACCESS_KEY_ID and
# R2_SECRET_ACCESS_KEY. Repeating it with the same files is harmless; a file
# once handed over is never replaced.
set -euo pipefail

fail() { printf '::error::AR360 %s\n' "$*" >&2; exit 1; }

for tool in curl jq openssl sha256sum; do
  command -v "$tool" >/dev/null || fail "$tool is missing on this runner"
done
for name in PROJECT TAG COMMIT FILES R2_ACCOUNT_ID R2_BUCKET HANDOVER_KEY R2_ACCESS_KEY_ID R2_SECRET_ACCESS_KEY; do
  [[ -n "${!name:-}" ]] || fail "$name is not set"
done
[[ "$PROJECT" =~ ^[a-z0-9][a-z0-9-]{1,63}$ ]] || fail 'the project name is malformed'
[[ "$TAG" =~ ^[a-z0-9][a-z0-9.-]*$ ]] || fail 'the tag is malformed'
[[ "$COMMIT" =~ ^[0-9a-f]{40}$ ]] || fail 'the commit is malformed'
[[ "$R2_ACCOUNT_ID" =~ ^[0-9a-f]{32}$ && "$R2_BUCKET" =~ ^[a-z0-9-]+$ ]] || fail 'the inbox is malformed'

umask 077
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
sha() { sha256sum "$1" | cut -d' ' -f1; }

# The credential goes through standard input, so no process list shows it.
# request <method> <key> <answer file> [<body file>]; prints the HTTP status.
request() {
  local digest options=()
  digest=$(sha "${4:-/dev/null}")
  [[ $# -lt 4 ]] || options=(--upload-file "$4" --header 'If-None-Match: *')
  printf 'user = "%s:%s"\n' "$R2_ACCESS_KEY_ID" "$R2_SECRET_ACCESS_KEY" \
    | curl --config - --silent --show-error --max-time 600 --proto '=https' \
        --aws-sigv4 'aws:amz:auto:s3' --header "x-amz-content-sha256: $digest" \
        --request "$1" ${options[@]+"${options[@]}"} --output "$3" --write-out '%{http_code}' \
        "https://$R2_ACCOUNT_ID.r2.cloudflarestorage.com/$R2_BUCKET/$PROJECT/$TAG/$2"
}

# put <file> <name>
put() {
  local status
  status=$(request PUT "$2" "$work/answer" "$1") || fail "cannot reach the inbox for $2"
  case "$status" in
    200) printf 'handed over %s\n' "$2" ;;
    412)
      status=$(request GET "$2" "$work/there") || fail "cannot read $2 back"
      [[ "$status" == 200 ]] && cmp -s "$work/there" "$1" || fail "$2 was handed over before with other content"
      printf 'the inbox already holds %s\n' "$2" ;;
    *) fail "the inbox answers HTTP $status for $2" ;;
  esac
}

assets='[]'; paths=()
while IFS= read -r path; do
  [[ -n "$path" ]] || continue
  name=${path##*/}
  [[ -f "$path" && ! -L "$path" && -s "$path" ]] || fail "$path is not a file"
  [[ "$name" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ && "$name" != handover.json* ]] || fail "the file name $name is not allowed"
  jq -e --arg name "$name" 'all(.[]; .name != $name)' <<< "$assets" >/dev/null || fail "$name is listed twice"
  assets=$(jq -c --arg name "$name" --arg sha256 "$(sha "$path")" '. + [{$name, $sha256}]' <<< "$assets")
  paths+=("$path")
done <<< "$FILES"
((${#paths[@]})) || fail 'no file to hand over'

jq -n --arg project "$PROJECT" --arg tag "$TAG" --arg commit "$COMMIT" --argjson assets "$assets" \
  '{type: "release-hub/handover/v1", $project, $tag, $commit, $assets}' > "$work/handover.json"
printf '%s\n' "$HANDOVER_KEY" > "$work/key.pem"
openssl pkeyutl -sign -rawin -inkey "$work/key.pem" -in "$work/handover.json" -out "$work/signature" 2>/dev/null \
  || fail 'cannot sign with the handover key'
rm -f -- "$work/key.pem"
[[ "$(wc -c < "$work/signature")" -eq 64 ]] || fail 'the handover key is not an Ed25519 key'
openssl base64 -A -in "$work/signature" -out "$work/handover.json.sig"

# The signature comes last: without it the hub accepts nothing.
for path in "${paths[@]}"; do put "$path" "${path##*/}"; done
put "$work/handover.json" handover.json
put "$work/handover.json.sig" handover.json.sig
