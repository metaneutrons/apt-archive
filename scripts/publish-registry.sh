#!/usr/bin/env bash
# Carries a change prepared by check-registry.sh to the Cargo registry.
#
#   publish-registry.sh preflight --change-dir <directory>   reads the bucket only
#   publish-registry.sh crates    --change-dir <directory>   makes the archives available
#   publish-registry.sh index     --change-dir <directory>   announces them
#   publish-registry.sh verify    --change-dir <directory>   needs no credential
#
# All but `verify` need R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY. Cargo only
# follows the index, so nobody notices the archives before `index` runs.
# Repeating any step after a success is harmless.
set -euo pipefail

fail() { printf '::error::AR340 %s\n' "$*" >&2; exit 1; }

step=${1:-}
[[ $# -eq 3 && "$2" == --change-dir && -n "$3" ]] \
  || fail 'usage: <preflight|crates|index|verify> --change-dir <directory>'
change=$(unset CDPATH; cd -- "$3" && pwd -P) || fail 'the change directory is missing'

field() { jq -er --arg name "$1" '.[$name] | strings' "$change/plan.json" || fail "plan.json lacks $1"; }
sha() { sha256sum "$1" | cut -d' ' -f1; }
version=$(field version); base_url=$(field base_url); bucket=$(field bucket); account_id=$(field account_id)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail 'the version is malformed'
[[ "$base_url" =~ ^https://[a-z0-9.-]+$ ]] || fail 'the registry address is malformed'
[[ "$bucket" =~ ^[a-z0-9-]+$ && "$account_id" =~ ^[0-9a-f]{32}$ ]] || fail 'the bucket is malformed'

rows=$(jq -er '.crates[] | [.name, .index_path, .sha256, .index_sha256, .index_base] | join(" ")' \
  "$change/plan.json") || fail 'plan.json lists no crates'
while read -r name path crate_sha index_sha base; do
  [[ "$name" =~ ^[a-z0-9][a-z0-9-]{1,63}$ && "$path" =~ ^[a-z0-9-]+(/[a-z0-9-]+){1,2}$ && "$path" == */"$name" ]] \
    || fail 'a crate is malformed'
  [[ -z "$base" || "$base" =~ ^[0-9a-f]{64}$ ]] || fail 'a base digest is malformed'
  [[ "$(sha "$change/$name-$version.crate")" == "$crate_sha" ]] || fail "the archive of $name is not the checked file"
  [[ "$(sha "$change/$name.index")" == "$index_sha" ]] || fail "the index of $name is not the checked file"
done <<< "$rows"
page_sha=$(jq -er '.page.sha256 | strings' "$change/plan.json") || fail 'plan.json lacks the page'
page_base=$(jq -r '.page.base' "$change/plan.json")
[[ "$(sha "$change/index.html")" == "$page_sha" ]] || fail 'the page is not the checked file'

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
# shellcheck source=scripts/r2.sh
. "$(dirname -- "$0")/r2.sh"
[[ "$step" == verify ]] || r2_credential

# replace <key> <file> <checked base digest> <content type>: only if the object
# is still the one the check saw. Fails if it already is the file.
replace() {
  local etag now='' condition=(--if-none-match '*')
  # Callers test the result, so `set -e` does not apply in here.
  etag=$(fetch "$1" "$work/current" < /dev/null) || exit 1
  if [[ -n "$etag" ]]; then
    ! cmp -s "$work/current" "$2" || return 1
    now=$(sha "$work/current"); condition=(--if-match "$etag")
  fi
  [[ "$now" == "$3" ]] || fail "$1 changed since the check; run it again"
  r2 put-object --bucket "$bucket" --key "$1" --body "$2" --content-type "$4" \
    --cache-control 'public, max-age=60' "${condition[@]}" >/dev/null < /dev/null || fail "cannot upload $1"
}

case "$step" in
  preflight)
    r2 head-bucket --bucket "$bucket" >/dev/null || fail "cannot reach bucket $bucket"
    ;;
  crates)
    while read -r name _; do
      key="crates/$name/$name-$version.crate"; file="$change/$name-$version.crate"
      etag=$(fetch "$key" "$work/crate" < /dev/null)
      if [[ -n "$etag" ]]; then
        cmp -s "$work/crate" "$file" || fail "$key exists with other content"
        printf 'the bucket already holds %s\n' "$key"
      else
        r2 put-object --bucket "$bucket" --key "$key" --body "$file" \
          --content-type application/gzip --cache-control 'public, max-age=31536000, immutable' \
          --if-none-match '*' >/dev/null < /dev/null || fail "cannot upload $key"
      fi
    done <<< "$rows"
    ;;
  index)
    # Every archive first: an index line must never lead to nothing.
    while read -r name _; do
      serves "$base_url/crates/$name/$name-$version.crate" "$change/$name-$version.crate" < /dev/null \
        || fail "the registry does not serve $name $version"
    done <<< "$rows"
    while read -r name path _ _ base; do
      if replace "$path" "$change/$name.index" "$base" 'text/plain; charset=utf-8'; then
        printf 'announced %s %s\n' "$name" "$version"
      else
        printf 'the index already announces %s %s\n' "$name" "$version"
      fi
    done <<< "$rows"
    # Last, so the page never names a crate the index does not know.
    if replace index.html "$change/index.html" "$page_base" 'text/html; charset=utf-8'; then
      printf 'replaced the page\n'
    fi
    ;;
  verify)
    while read -r name path _; do
      serves "$base_url/$path" "$change/$name.index" < /dev/null || fail "the index does not announce $name $version"
      serves "$base_url/crates/$name/$name-$version.crate" "$change/$name-$version.crate" < /dev/null \
        || fail "the registry does not serve $name $version"
    done <<< "$rows"
    serves "$base_url/index.html" "$change/index.html" || fail 'the registry does not serve the page'
    printf 'Cargo gets exactly the checked files of %s %s\n' "$(field project)" "$version"
    ;;
  *) fail "unknown step: $step" ;;
esac
