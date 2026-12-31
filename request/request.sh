#!/usr/bin/env bash
# Starts one publication in release-hub and waits for exactly that run. Reads
# CHANNEL, PROJECT, TAG, DOMAIN, DISPATCH_TOKEN and GH_TOKEN. The caller limits
# the time with timeout-minutes. Repeating a request is harmless.
set -euo pipefail

fail() { printf '::error::AR290 %s\n' "$*" >&2; exit 1; }

command -v gh >/dev/null || fail 'gh is missing on this runner'
hub=repos/metaneutrons/release-hub/actions
inputs=(-f "inputs[project]=$PROJECT")
case "$CHANNEL" in
  apt) workflow=publish.yml; inputs+=(-f "inputs[domain]=$DOMAIN") ;;
  homebrew | aur | sparkle | registry) workflow=publish-$CHANNEL.yml; inputs+=(-f "inputs[tag]=$TAG") ;;
  crates) workflow=check-crates.yml; inputs+=(-f "inputs[tag]=$TAG") ;;
  *) fail "unknown channel: $CHANNEL" ;;
esac

# GitHub names the run it started, so no other run can be mistaken for it.
run=$(GH_TOKEN="$DISPATCH_TOKEN" gh api -X POST "$hub/workflows/$workflow/dispatches" \
  -f ref=main -F return_run_details=true "${inputs[@]}" --jq .workflow_run_id) \
  || fail "the hub did not accept the $CHANNEL request for $PROJECT"
[[ "$run" =~ ^[0-9]+$ ]] || fail 'the hub named no run'
url="https://github.com/metaneutrons/release-hub/actions/runs/$run"
printf '::notice::%s of %s %s: %s\n' "$CHANNEL" "$PROJECT" "$TAG" "$url"

unread=0
while true; do
  if state=$(gh api "$hub/runs/$run" --jq '.status + " " + (.conclusion // "")'); then
    unread=0
    case "$state" in
      'completed success') break ;;
      completed*) fail "the hub reports ${state#completed } for $CHANNEL of $PROJECT: $url" ;;
    esac
  elif ((++unread == 10)); then
    fail "cannot read the state of $url"
  fi
  sleep "${POLL_SECONDS:-20}"
done
printf '%s of %s %s is published\n' "$CHANNEL" "$PROJECT" "$TAG"
