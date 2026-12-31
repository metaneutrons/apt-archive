#!/usr/bin/env bash
# Checks what a project's release would change in its Sparkle feed, and writes
# nothing outside the given output directory.
#
#   check-sparkle.sh --project <name> --tag <tag> --output-dir <new directory> \
#     [--handover-dir <directory>]
#
# It needs a GH_TOKEN with public read access and no publication credential. A
# project outside GitHub needs the directory of fetch-handover.sh instead.
# The app is never started. Afterwards the directory holds the verdict, the
# exact difference to the public feed and, for a change, change/ with all that
# publish-sparkle.sh needs.
set -euo pipefail

fail() { printf '::error::AR270 %s\n' "$*" >&2; exit 1; }

project=''; tag=''; output=''; handover=''
while (($#)); do
  [[ $# -ge 2 && -n "$2" ]] || fail "$1 requires a value"
  case "$1" in
    --project)    project=$2 ;;
    --tag)        tag=$2 ;;
    --output-dir) output=$2 ;;
    --handover-dir) handover=$2 ;;
    *) fail "unknown argument: $1" ;;
  esac
  shift 2
done
for name in project tag output; do
  [[ -n "${!name}" ]] || fail "--$name is required"
done
[[ ! -e "$output" && ! -L "$output" ]] || fail 'output-dir must be a new path'

root=$(unset CDPATH; cd -- "$(dirname -- "$0")/.." && pwd -P)
tool=${AR_ARCHIVE_TOOL:-"$root/target/release/apt-archive-tool"}
channel="$root/channels/sparkle.toml"
[[ -x "$tool" && ! -L "$tool" ]] \
  || fail 'the Rust archive tool is missing; build it with cargo build --release --locked'

# Validates project and tag before either reaches gh.
row=$("$tool" sparkle-project --channel "$channel" --project "$project" --tag "$tag") \
  || fail 'the request does not match the channel manifest'
IFS=$'\t' read -r source_repo workflow source_ref archive app base_url bucket account_id inbox <<< "$row"

mkdir -p "$output"
if [[ "$inbox" != - ]]; then
  [[ -d "$handover" ]] || fail "$project is handed over; --handover-dir is required"
  # Vouched for by the project's handover key, and by nobody else.
  "$tool" handover-check --channel "$channel" --project "$project" --tag "$tag" \
    --statement "$handover/handover.json" --signature "$handover/handover.json.sig" \
    > "$output/release.json" || fail 'the handover was refused'
  hosting=site
  cp "$handover/$archive" "$output/app-archive"
  cp "$handover/$archive.edsig" "$output/archive.edsig"
else
  [[ -z "$handover" ]] || fail "$project is not handed over"
  # Everybody can download the assets of a public repository, so its archive is
  # not copied. Anything but a clear answer ends the run.
  case "$(gh api "repos/$source_repo" --jq .private)" in
    false) hosting=release ;;
    true)  hosting=site ;;
    *) fail "cannot tell whether $source_repo is public" ;;
  esac
  gh release view "$tag" -R "$source_repo" \
    --json tagName,isDraft,isPrerelease,assets > "$output/release.json" \
    || fail "cannot read release $tag of $source_repo"
  gh release download "$tag" -R "$source_repo" --pattern "$archive" \
    --output "$output/app-archive" || fail "$tag carries no $archive"
  gh release download "$tag" -R "$source_repo" --pattern "$archive.edsig" \
    --output "$output/archive.edsig" || fail "$tag carries no $archive.edsig"

  # An annotated tag resolves to a tag object; the commits endpoint peels it.
  commit=$(gh api "repos/$source_repo/commits/refs/tags/$tag" --jq .sha) \
    || fail "cannot resolve $tag"
  [[ "$commit" =~ ^[0-9a-f]{40}$ ]] || fail "$tag does not resolve to a commit"

  # Built by this workflow, on a hosted runner, from the commit the tag names
  # today. The Sparkle signature is checked separately and says who released it.
  gh attestation verify "$output/app-archive" --repo "$source_repo" \
    --signer-workflow "$source_repo/$workflow" --source-ref "$source_ref" \
    --source-digest "$commit" --deny-self-hosted-runners >/dev/null \
    || fail "the attestation of $archive does not match $tag"
fi

case "$archive" in
  *.zip) unzip -p "$output/app-archive" "$app/Contents/Info.plist" > "$output/Info.plist" ;;
  *.dmg)
    # The app lies in the root of the volume, whose name leads every path.
    plist=$(7z l -ba -slt "$output/app-archive" | sed -n 's/^Path = //p' \
      | awk -F/ -v app="$app" 'NF == 4 && $2 == app && $3 == "Contents" && $4 == "Info.plist"')
    [[ -n "$plist" && "$plist" != *$'\n'* ]] || fail "$archive does not carry exactly one $app"
    7z x -so -spd "$output/app-archive" "$plist" > "$output/Info.plist" ;;
  *) false ;;
esac || fail "$archive carries no $app"

# Only a 404 means that there is no feed yet.
status=$(curl --silent --show-error --max-time 30 --proto '=https' \
  --header 'Cache-Control: no-cache' --output "$output/current.xml" --write-out '%{http_code}' \
  "$base_url/$project/appcast.xml") || fail 'the public feed cannot be read'
case "$status" in
  200) base=$(sha256sum "$output/current.xml" | cut -d' ' -f1) ;;
  404) rm -f -- "$output/current.xml"; base='' ;;
  *) fail "the public feed answers HTTP $status" ;;
esac

"$tool" sparkle-check --channel "$channel" --project "$project" --tag "$tag" \
  --archive "$output/app-archive" --signature "$output/archive.edsig" --hosting "$hosting" \
  --info "$output/Info.plist" --current-feed "$output/current.xml" \
  --feed "$output/appcast.xml" < "$output/release.json" > "$output/verdict.json" \
  || fail 'the update was refused'

current="$output/current.xml"
[[ -f "$current" ]] || current=/dev/null
diff -u --label public --label released "$current" "$output/appcast.xml" > "$output/feed.diff" || true

if [[ "$(jq -r .action "$output/verdict.json")" != unchanged ]]; then
  mkdir "$output/change"
  cp "$output/app-archive" "$output/appcast.xml" "$output/change/"
  jq -n --arg base "$base" --arg base_url "$base_url" --arg bucket "$bucket" \
    --arg account_id "$account_id" --arg hosting "$hosting" --slurpfile verdict "$output/verdict.json" \
    '{$base, $base_url, $bucket, $account_id, $hosting}
     + ($verdict[0] | {project, tag, version, archive, archive_url, sha256, feed_sha256, feed_address})' \
    > "$output/change/plan.json"
fi

cat "$output/verdict.json"
