#!/usr/bin/env bash
# Contract of publish-registry.sh against a directory that stands in for the
# bucket, with stand-ins for aws and curl. No network, no real key.
set -euo pipefail
here=$(unset CDPATH; cd -- "$(dirname -- "$0")" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
die() { printf '::error::%s\n' "$1" >&2; exit 1; }

export WORK="$work" POLL_SECONDS=0 R2_ACCESS_KEY_ID=stand-in R2_SECRET_ACCESS_KEY=stand-in
mkdir -p "$work/bin" "$work/change" "$work/bucket"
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
    mkdir -p "$(dirname "$file")"; cp "$body" "$file"; echo "$key" >> "$WORK/writes" ;;
  *) exit 254 ;;
esac
AWS
cat > "$work/bin/curl" <<'CURL'
#!/usr/bin/env bash
while (($#)); do case "$1" in --output) out=$2; shift 2 ;; https://*) url=$1; shift ;; *) shift ;; esac; done
[[ "$url" == https://crates.example.org/* ]] || exit 1
cp "$WORK/bucket/${url#https://crates.example.org/}" "$out" 2>/dev/null
CURL
chmod +x "$work/bin/aws" "$work/bin/curl"
PATH="$work/bin:$PATH"

sha() { sha256sum "$1" | cut -d' ' -f1; }
base() { if [[ -f "$work/bucket/$1" ]]; then sha "$work/bucket/$1"; fi; }
# prepare <version>: both crates, each index extended from the public one
prepare() {
  local name path list='[]'
  rm -f "$work/change"/*
  for name in demo-sys demo; do
    path="de/mo/$name"
    printf '%s %s' "$name" "$1" > "$work/change/$name-$1.crate"
    { cat "$work/bucket/$path" 2>/dev/null || true; echo "line $name $1"; } > "$work/change/$name.index"
    list=$(jq -c --arg name "$name" --arg path "$path" --arg base "$(base "$path")" \
      --arg sha "$(sha "$work/change/$name-$1.crate")" --arg index "$(sha "$work/change/$name.index")" \
      '. + [{$name, index_path: $path, index_base: $base, sha256: $sha, index_sha256: $index}]' <<< "$list")
  done
  printf 'page %s' "$1" > "$work/change/index.html"
  jq -n --arg version "$1" --argjson crates "$list" --arg base "$(base index.html)" \
    --arg page "$(sha "$work/change/index.html")" --arg account "$(printf 'a%.0s' {1..32})" \
    '{project: "demo", tag: "v\($version)", $version, $crates,
      page: {$base, sha256: $page}, base_url: "https://crates.example.org",
      bucket: "crates", account_id: $account}' > "$work/change/plan.json"
}
run() { "$here/publish-registry.sh" "$1" --change-dir "$work/change" > "$work/out" 2>&1; }
passes() { run "$1" || { cat "$work/out"; die "$2"; }; }
refused() { if run "$1"; then die "$3"; fi; grep -Fq "$2" "$work/out" || { cat "$work/out"; die "$3 (other reason)"; }; }
writes() { wc -l < "$work/writes" | tr -d ' '; }

prepare 1.0.0
passes preflight 'the bucket was not found'
[[ ! -e "$work/writes" ]] || die 'the preflight wrote something'
refused index 'does not serve demo-sys 1.0.0' 'a missing archive was announced'
[[ ! -e "$work/writes" ]] || die 'a refused index wrote something'
passes crates 'a first upload failed'
[[ ! -e "$work/bucket/de" ]] || die 'the archive step announced something'
passes index 'a first index failed'
passes verify 'the published files were not recognised'
[[ "$(paste -sd' ' "$work/writes")" == \
  'crates/demo-sys/demo-sys-1.0.0.crate crates/demo/demo-1.0.0.crate de/mo/demo-sys de/mo/demo index.html' ]] \
  || die 'the files were not written in the declared order'
passes crates 'a repeated upload failed'; passes index 'a repeated index failed'
[[ "$(writes)" == 5 ]] || die 'a repetition wrote something'

# The next version, interrupted between the two index files and then completed.
prepare 1.1.0
passes crates 'a second upload failed'
cp "$work/change/demo-sys.index" "$work/bucket/de/mo/demo-sys"
passes index 'an interrupted run was not completed'
passes verify 'the update was not recognised'
[[ "$(cat "$work/bucket/de/mo/demo")" == $'line demo 1.0.0\nline demo 1.1.0' ]] || die 'an older version disappeared'

# Another writer between check and publication.
prepare 1.2.0
passes crates 'a third upload failed'
echo 'line demo 9.9.9' >> "$work/bucket/de/mo/demo"
refused index 'changed since the check' 'a stale check was published'
grep -Fq 'line demo 9.9.9' "$work/bucket/de/mo/demo" || die 'a foreign line was lost'

prepare 1.2.1
passes crates 'an upload before a changed page failed'
passes index 'an index with its page failed'
prepare 1.2.2
passes crates 'an upload before a changed page failed'
echo edited > "$work/bucket/index.html"
refused index 'index.html changed since the check' 'a foreign page was replaced'
[[ "$(cat "$work/bucket/index.html")" == edited ]] || die 'a foreign page was lost'
refused verify 'does not serve the page' 'another page was accepted'

prepare 1.3.0
passes crates 'an upload before an unreadable index failed'
touch "$work/broken"
before=$(writes)
refused index 'cannot read de/mo/demo-sys' 'an unreadable index counted as missing'
[[ "$(writes)" == "$before" ]] || die 'an unreadable index was written'
rm "$work/broken"
printf 'other' > "$work/bucket/crates/demo/demo-1.3.0.crate"
refused crates 'exists with other content' 'a published archive was replaced'
refused verify 'does not announce' 'an unpublished version was accepted'
touch "$work/broken"
refused crates 'cannot read crates/demo-sys/' 'an unreadable object counted as missing'
rm "$work/broken"
R2_ACCESS_KEY_ID='' refused crates 'is not set' 'an upload without a key was attempted'
echo more >> "$work/change/demo.index"
refused index 'is not the checked file' 'a file other than the checked one was accepted'
prepare 1.4.0
echo more >> "$work/change/index.html"
refused index 'the page is not the checked file' 'a page other than the checked one was accepted'
prepare 1.4.0
jq '.crates[0].index_path = "../demo-sys"' "$work/change/plan.json" > "$work/plan"
cp "$work/plan" "$work/change/plan.json"
refused crates 'a crate is malformed' 'a path outside the index was accepted'
echo 'publish-registry: all contracts hold'
