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

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
# shellcheck source=scripts/r2.sh
. "$(dirname -- "$0")/r2.sh"
[[ "$step" == verify ]] || r2_credential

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
      etag=$(fetch "$path" "$work/index" < /dev/null)
      if [[ -n "$etag" ]] && cmp -s "$work/index" "$change/$name.index"; then
        printf 'the index already announces %s %s\n' "$name" "$version"
        continue
      fi
      now=''; condition=(--if-none-match '*')
      if [[ -n "$etag" ]]; then now=$(sha "$work/index"); condition=(--if-match "$etag"); fi
      [[ "$now" == "$base" ]] || fail "the index of $name changed since the check; run it again"
      r2 put-object --bucket "$bucket" --key "$path" --body "$change/$name.index" \
        --content-type 'text/plain; charset=utf-8' --cache-control 'public, max-age=60' \
        "${condition[@]}" >/dev/null < /dev/null || fail "cannot upload the index of $name"
      printf 'announced %s %s\n' "$name" "$version"
    done <<< "$rows"
    ;;
  verify)
    while read -r name path _; do
      serves "$base_url/$path" "$change/$name.index" < /dev/null || fail "the index does not announce $name $version"
      serves "$base_url/crates/$name/$name-$version.crate" "$change/$name-$version.crate" < /dev/null \
        || fail "the registry does not serve $name $version"
    done <<< "$rows"
    printf 'Cargo gets exactly the checked files of %s %s\n' "$(field project)" "$version"
    ;;
  *) fail "unknown step: $step" ;;
esac
