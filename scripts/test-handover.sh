#!/usr/bin/env bash
# A release travels from handover.sh through a directory that stands in for the
# inbox to the archive tool, signed with a throwaway key. No network.
set -euo pipefail
root=$(unset CDPATH; cd -- "$(dirname -- "$0")/.." && pwd -P)
tool=${AR_ARCHIVE_TOOL:-"$root/target/debug/apt-archive-tool"}
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
die() { printf '::error::%s\n' "$1" >&2; cat "$work/out" >&2; exit 1; }
[[ -x "$tool" ]] || { echo 'build the archive tool first' >&2; exit 1; }

mkdir -p "$work/bin" "$work/inbox"
cat > "$work/bin/curl" <<'CURL'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$WORK/calls"
grep -Fxq 'user = "id:secret-value"' || exit 9
while (($#)); do
  case "$1" in
    --upload-file) body=$2; shift 2 ;; --output) out=$2; shift 2 ;; --request) method=$2; shift 2 ;;
    'If-None-Match: *') once=1; shift ;; https://*) url=$1; shift ;; *) shift ;;
  esac
done
[[ ! -e "$WORK/denied" ]] || { printf 403; exit 0; }
file="$WORK/inbox/${url#*/release-inbox/}"
if [[ "$method" == GET ]]; then cp "$file" "$out"; printf 200; exit 0; fi
[[ -n "${once:-}" ]] || { printf 500; exit 0; }
[[ ! -e "$file" ]] || { printf 412; exit 0; }
mkdir -p "${file%/*}"; cp "$body" "$file"; printf 200
CURL
cat > "$work/bin/aws" <<'AWS'
#!/usr/bin/env bash
while (($#)); do case "$1" in --key) key=$2; shift 2 ;; --*) shift 2 ;; *) last=$1; shift ;; esac; done
[[ -f "$WORK/inbox/$key" ]] || { echo '(NoSuchKey)' >&2; exit 254; }
cp "$WORK/inbox/$key" "$last"; echo '{"ETag":"x"}'
AWS
chmod +x "$work/bin/curl" "$work/bin/aws"
account=$(printf 'a%.0s' {1..32})
export WORK="$work" PATH="$work/bin:$PATH" R2_ACCESS_KEY_ID=id R2_SECRET_ACCESS_KEY=secret-value
export PROJECT=demo TAG=v1.0.0 COMMIT R2_ACCOUNT_ID=$account R2_BUCKET=release-inbox FILES HANDOVER_KEY
COMMIT=$(printf 'c%.0s' {1..40})
openssl genpkey -algorithm ed25519 -out "$work/key.pem" 2>/dev/null
HANDOVER_KEY=$(cat "$work/key.pem")
public=$(openssl pkey -in "$work/key.pem" -pubout -outform DER | tail -c 32 | openssl base64 -A)
echo app > "$work/demo-v1.0.0.dmg"; echo signature > "$work/demo-v1.0.0.dmg.edsig"
FILES="$work/demo-v1.0.0.dmg
$work/demo-v1.0.0.dmg.edsig
"
cat > "$work/sparkle.toml" <<TOML
[site]
base_url = "https://updates.example.org"
bucket = "updates"
account_id = "$account"
inbox = "release-inbox"
[[projects]]
name = "demo"
source_repo = "owner/demo"
handover_key = "$public"
tag_prefix = "v"
archive = "demo-{tag}.dmg"
app = "Demo.app"
bundle_id = "org.example.demo"
public_key = "+MmdAm0kxYH9kJQdOMHIOpzexBiZuqXHMWO6rts7qAs="
TOML

hand_over() { "$root/handover/handover.sh" > "$work/out" 2>&1; }
take() {
  rm -rf -- "$work/taken"
  "$root/scripts/fetch-handover.sh" --account "$account" --bucket release-inbox --project demo \
    --tag v1.0.0 --archive demo-v1.0.0.dmg --output-dir "$work/taken" > "$work/out" 2>&1
}
accepted() {
  "$tool" handover-check --channel "$work/sparkle.toml" --project demo --tag v1.0.0 \
    --statement "$work/taken/handover.json" --signature "$work/taken/handover.json.sig" \
    > "$work/release.json" 2> "$work/out"
}

if take; then die 'an empty inbox was accepted'; fi
hand_over || die 'a complete release was refused'
! grep -Fq secret-value "$work/calls" || die 'the credential is visible in the process list'
[[ "$(tail -n 1 "$work/calls")" == */demo/v1.0.0/handover.json.sig ]] || die 'the signature does not come last'
take || die 'the release cannot be taken out'
accepted || die 'the tool refuses what the action signed'
jq -e --arg digest "sha256:$(sha256sum "$work/demo-v1.0.0.dmg" | cut -d' ' -f1)" \
  '.tagName == "v1.0.0" and (.isDraft or .isPrerelease | not)
   and any(.assets[]; .name == "demo-v1.0.0.dmg" and .digest == $digest)' "$work/release.json" >/dev/null \
  || die 'the release is described wrongly'

hand_over || die 'repeating the same handover was refused'
echo other > "$work/demo-v1.0.0.dmg"
if hand_over; then die 'a file in the inbox was replaced'; fi
echo app > "$work/demo-v1.0.0.dmg"

sed -i.bak 's/v1\.0\.0/v1.0.1/' "$work/taken/handover.json"
if accepted; then die 'a changed statement was accepted'; fi
rm -rf -- "$work/inbox/demo"
HANDOVER_KEY=$(openssl genpkey -algorithm ed25519 2>/dev/null)
hand_over && take || die 'the second handover failed'
if accepted; then die 'a foreign key was accepted'; fi
rm -rf -- "$work/inbox/demo"; : > "$work/denied"
if hand_over; then die 'a refused upload counted as handed over'; fi
rm -- "$work/denied"
HANDOVER_KEY=$(openssl genpkey -algorithm RSA 2>/dev/null)
if hand_over; then die 'an RSA key was accepted'; fi
[[ ! -e "$work/inbox/demo" ]] || die 'files arrived without a valid signature'
echo 'handover: all contracts hold'
