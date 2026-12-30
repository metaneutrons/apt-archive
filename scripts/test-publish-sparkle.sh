#!/usr/bin/env bash
# Contract of publish-sparkle.sh against a directory that stands in for the
# bucket, with stand-ins for aws and curl. No network, no real key.
set -euo pipefail
here=$(unset CDPATH; cd -- "$(dirname -- "$0")" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
die() { printf '::error::%s\n' "$1" >&2; exit 1; }

export WORK="$work" POLL_SECONDS=0 R2_ACCESS_KEY_ID=stand-in R2_SECRET_ACCESS_KEY=stand-in
mkdir -p "$work/bin" "$work/change" "$work/bucket/demo"
cat > "$work/bin/aws" <<'AWS'
#!/usr/bin/env bash
# s3api --endpoint-url URL <operation> --bucket B [--key K] ...
set -euo pipefail
operation=$4; shift 4
key=''; body=''; match=''; none=''; last=''
while (($#)); do
  case "$1" in
    --key) key=$2; shift 2 ;; --body) body=$2; shift 2 ;;
    --if-match) match=$2; shift 2 ;; --if-none-match) none=$2; shift 2 ;;
    --*) shift 2 ;; *) last=$1; shift ;;
  esac
done
file="$WORK/bucket/$key"
etag() { sha256sum "$1" | cut -c1-32; }
case "$operation" in
  head-bucket) [[ -d "$WORK/bucket" ]] ;;
  get-object)
    [[ ! -e "$WORK/broken" ]] || { echo 'AccessDenied' >&2; exit 254; }
    [[ -f "$file" ]] || { echo 'An error occurred (NoSuchKey)' >&2; exit 254; }
    cp "$file" "$last"; printf '{"ETag":"%s"}\n' "$(etag "$file")" ;;
  put-object)
    [[ -n "$match$none" ]] || { echo 'unconditional write' >&2; exit 254; }
    [[ -z "$none" || ! -f "$file" ]] || exit 254
    [[ -z "$match" || "$(etag "$file")" == "$match" ]] || exit 254
    cp "$body" "$file"; echo "$key" >> "$WORK/writes" ;;
  *) exit 254 ;;
esac
AWS
cat > "$work/bin/curl" <<'CURL'
#!/usr/bin/env bash
while (($#)); do case "$1" in --output) out=$2; shift 2 ;; https://*) url=$1; shift ;; *) shift ;; esac; done
case "$url" in
  https://github.com/owner/demo/releases/download/v*/demo-v*.zip)
    cp "$WORK/github/${url#https://github.com/owner/demo/releases/download/}" "$out" 2>/dev/null ;;
  https://updates.example.org/demo/appcast.xml) cp "$WORK/bucket/demo/appcast.xml" "$out" ;;
  *) exit 1 ;;
esac
CURL
chmod +x "$work/bin/aws" "$work/bin/curl"
PATH="$work/bin:$PATH"

sha() { sha256sum "$1" | cut -d' ' -f1; }
plan() {
  jq -n --arg base "$1" --arg version "$2" --arg a "$(sha "$work/change/archive.zip")" \
    --arg f "$(sha "$work/change/appcast.xml")" --arg account "$(printf 'a%.0s' {1..32})" \
    '{$base, $version, project: "demo", source_repo: "owner/demo", tag: "v\($version)", archive: "demo-v\($version).zip",
      sha256: $a, feed_sha256: $f, base_url: "https://updates.example.org", bucket: "updates",
      account_id: $account}' > "$work/change/plan.json"
}
run() { "$here/publish-sparkle.sh" "$1" --change-dir "$work/change" > "$work/out" 2>&1; }
passes() { run "$1" || { cat "$work/out"; die "$2"; }; }
refused() { if run "$1"; then die "$3"; fi; grep -Fq "$2" "$work/out" || { cat "$work/out"; die "$3 (other reason)"; }; }
writes() { wc -l < "$work/writes" | tr -d ' '; }
bucket="$work/bucket/demo"

printf 'app 1' > "$work/change/archive.zip"; printf 'feed 1' > "$work/change/appcast.xml"
plan '' 1.0.0
passes preflight 'the bucket was not found'
[[ ! -e "$work/writes" ]] || die 'the preflight wrote something'
refused feed 'does not serve demo-v1.0.0.zip' 'a missing archive was announced'
mkdir -p "$work/github/v1.0.0" "$work/github/v1.1.0"
cp "$work/change/archive.zip" "$work/github/v1.0.0/demo-v1.0.0.zip"
R2_ACCESS_KEY_ID='' passes archive 'a public asset required credentials'
[[ ! -e "$bucket/appcast.xml" ]] || die 'the archive step announced something'
passes feed 'a first feed failed'
passes verify 'the published files were not recognised'
[[ "$(writes)" == 1 ]] || die 'only one feed write expected'
passes archive 'a repeated check failed'; passes feed 'a repeated feed failed'
[[ "$(writes)" == 1 ]] || die 'a repetition wrote something'

# The next version, once with a stale and once with the current base.
first=$(sha "$bucket/appcast.xml")
printf 'app 2' > "$work/change/archive.zip"; printf 'feed 2' > "$work/change/appcast.xml"
plan '' 1.1.0
cp "$work/change/archive.zip" "$work/github/v1.1.0/demo-v1.1.0.zip"
passes archive 'a second asset check failed'
refused feed 'changed since the check' 'a stale check was published'
plan "$first" 1.1.0
passes feed 'an update failed'
passes verify 'the update was not recognised'
[[ "$(cat "$work/writes")" == $'demo/appcast.xml\ndemo/appcast.xml' ]] || die 'unexpected R2 writes'

touch "$work/broken"
refused feed 'cannot read demo/appcast.xml' 'an unreadable feed counted as missing'
rm "$work/broken"
printf 'app 3' > "$work/change/archive.zip"
refused archive 'is not the checked file' 'a file other than the checked one was accepted'
plan "$first" 1.1.0
refused archive 'does not serve' 'a published archive was replaced'
refused verify 'does not serve' 'foreign content was accepted'
R2_ACCESS_KEY_ID='' refused feed 'is not set' 'an upload without a key was attempted'
echo 'publish-sparkle: all contracts hold'
