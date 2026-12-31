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
  https://updates.example.org/*) cp "$WORK/bucket/${url#https://updates.example.org/}" "$out" ;;
  https://old.example.org/feed.xml) [[ -e "$WORK/redirected" ]] && cp "$WORK/bucket/demo/appcast.xml" "$out" ;;
  https://github.com/*) cp "$WORK/github/${url#https://github.com/}" "$out" ;;
  *) exit 1 ;;
esac 2>/dev/null
CURL
chmod +x "$work/bin/aws" "$work/bin/curl"
PATH="$work/bin:$PATH"

sha() { sha256sum "$1" | cut -d' ' -f1; }
hosting=site; site=https://updates.example.org/demo; address=$site/appcast.xml; type=zip
plan() {
  local url="$site/demo-v$2.$type"
  [[ "$hosting" == site ]] || url="https://github.com/owner/demo/releases/download/v$2/demo-v$2.zip"
  jq -n --arg base "$1" --arg version "$2" --arg a "$(sha "$work/change/app-archive")" \
    --arg f "$(sha "$work/change/appcast.xml")" --arg hosting "$hosting" --arg address "$address" --arg type "$type" --arg url "${3:-$url}" --arg account "$(printf 'a%.0s' {1..32})" \
    '{$base, $version, project: "demo", tag: "v\($version)", archive: "demo-v\($version).\($type)",
      sha256: $a, feed_sha256: $f, base_url: "https://updates.example.org", bucket: "updates",
      account_id: $account, $hosting, archive_url: $url, feed_address: $address}' > "$work/change/plan.json"
}
run() { "$here/publish-sparkle.sh" "$1" --change-dir "$work/change" > "$work/out" 2>&1; }
passes() { run "$1" || { cat "$work/out"; die "$2"; }; }
refused() { if run "$1"; then die "$3"; fi; grep -Fq "$2" "$work/out" || { cat "$work/out"; die "$3 (other reason)"; }; }
writes() { wc -l < "$work/writes" | tr -d ' '; }
bucket="$work/bucket/demo"

printf 'app 1' > "$work/change/app-archive"; printf 'feed 1' > "$work/change/appcast.xml"
plan '' 1.0.0
passes preflight 'the bucket was not found'
[[ ! -e "$work/writes" ]] || die 'the preflight wrote something'
refused feed 'demo-v1.0.0.zip does not serve' 'a missing archive was announced'
passes archive 'a first upload failed'
[[ ! -e "$bucket/appcast.xml" ]] || die 'the archive step announced something'
passes feed 'a first feed failed'
passes verify 'the published files were not recognised'
[[ "$(writes)" == 2 ]] || die 'a first publication is two writes'
passes archive 'a repeated upload failed'; passes feed 'a repeated feed failed'
[[ "$(writes)" == 2 ]] || die 'a repetition wrote something'

# The next version, once with a stale and once with the current base.
first=$(sha "$bucket/appcast.xml")
printf 'app 2' > "$work/change/app-archive"; printf 'feed 2' > "$work/change/appcast.xml"
plan '' 1.1.0
passes archive 'a second upload failed'
refused feed 'changed since the check' 'a stale check was published'
plan "$first" 1.1.0
passes feed 'an update failed'
passes verify 'the update was not recognised'
[[ -f "$bucket/demo-v1.0.0.zip" ]] || die 'an older archive disappeared'

touch "$work/broken"
refused feed 'cannot read demo/appcast.xml' 'an unreadable feed counted as missing'
rm "$work/broken"
printf 'app 3' > "$work/change/app-archive"
refused archive 'is not the checked file' 'a file other than the checked one was accepted'
plan "$first" 1.1.0
refused archive 'exists with other content' 'a published archive was replaced'
refused verify 'does not serve' 'foreign content was accepted'
R2_ACCESS_KEY_ID='' refused archive 'is not set' 'an upload without a key was attempted'

# A public release serves its own archive, so only the feed is written.
hosting=release; assets="$work/github/owner/demo/releases/download/v2.0.0"
before=$(writes); feed_now=$(sha "$bucket/appcast.xml"); mkdir -p "$assets"
printf 'app 4' > "$work/change/app-archive"; printf 'feed 4' > "$work/change/appcast.xml"
plan "$feed_now" 2.0.0
refused archive 'the release does not serve' 'a missing release asset was accepted'
printf 'other' > "$assets/demo-v2.0.0.zip"
refused feed 'does not serve the checked file' 'a replaced release asset was announced'
cp "$work/change/app-archive" "$assets/demo-v2.0.0.zip"
R2_ACCESS_KEY_ID='' passes archive 'a release asset was not recognised without a key'
[[ "$(writes)" == "$before" ]] || die 'the archive of a public release was uploaded'
passes feed 'a feed for a release asset failed'
passes verify 'the release asset was not recognised at the end'
[[ "$(writes)" == $((before + 1)) && ! -e "$bucket/demo-v2.0.0.zip" ]] \
  || die 'more than the feed was written for a public release'
for url in https://example.net/demo-v2.0.0.zip "$site/demo-v2.0.0.zip"; do
  plan "$feed_now" 2.0.0 "$url"
  refused archive 'download address is malformed' "the address $url was accepted"
done

# A disk image, for apps that ask an older address.
hosting=site; type=dmg; address=https://old.example.org/feed.xml
printf 'app 5' > "$work/change/app-archive"; printf 'feed 5' > "$work/change/appcast.xml"
plan "$(sha "$bucket/appcast.xml")" 3.0.0
passes archive 'a disk image was not uploaded'
passes feed 'a feed for a disk image failed'
refused verify 'does not lead to the feed' 'an address without a redirect went unnoticed'
touch "$work/redirected"
passes verify 'the redirected address was not recognised'
rm "$work/redirected"
plan '' 3.0.0
passes verify 'the first version must not need the redirect yet'
grep -Fq '::warning::redirect https://old.example.org/feed.xml' "$work/out" || die 'nobody was told about the redirect'
address='https://old.example.org/feed.xml?x'; plan '' 3.0.0
refused verify 'feed address is malformed' 'a malformed feed address was accepted'
address=$site/appcast.xml; type=pkg; plan '' 3.0.0
refused verify 'archive name is malformed' 'an installer package was accepted'
echo 'publish-sparkle: all contracts hold'
