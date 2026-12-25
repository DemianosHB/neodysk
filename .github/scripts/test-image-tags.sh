#!/usr/bin/env bash
# test-image-tags.sh -- fixtures for image-tags.sh: only the newest stable release moves
# `latest`; betas, development builds and rebuilds of an older release keep it where it is.

set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
SCRIPT="$ROOT/.github/scripts/image-tags.sh"

fail() { echo "FAIL: $*" >&2; exit 1; }

# expect <tag> <expected output, space separated> <existing git tags...>
expect() {
  local tag=$1 want=$2 got
  shift 2
  got=$(printf '%s\n' "$@" | bash "$SCRIPT" "$tag" | paste -sd' ') || fail "$tag: script failed"
  [ "$got" = "$want" ] || fail "$tag: expected '$want', got '$got'"
}

existing=(v1-archive v1.7.3 v2.9.0 v2.10.0 v3.0.0 v2-beta.12 v2.0.0-beta.11-DemianosN)

expect v3.0.0 "v3.0.0 latest" "${existing[@]}"
expect v3.1.0 "v3.1.0 latest" "${existing[@]}" v3.1.0
# The tag being built may not be in the list yet.
expect v3.1.0 "v3.1.0 latest" "${existing[@]}"
# Versions compare by number, not by text.
expect v3.10.0 "v3.10.0 latest" "${existing[@]}" v3.9.0
# Pre-releases never move latest, and never hold a stable release back.
expect v3.1.0-beta.1 "v3.1.0-beta.1" "${existing[@]}" v3.1.0-beta.1
expect v3.0.0 "v3.0.0 latest" "${existing[@]}" v3.1.0-beta.1
# A rebuild or a late fix of an older line does not downgrade latest.
expect v2.9.0 "v2.9.0" "${existing[@]}"
expect v2.10.1 "v2.10.1" "${existing[@]}" v2.10.1
# Development builds and free-form tags from a manual run.
expect rust-dev "rust-dev" "${existing[@]}"
expect v3 "v3" "${existing[@]}"
# No other tag at all.
expect v3.0.0 "v3.0.0 latest" ""

# A list longer than the pipe buffer must be read to the end, or its writer gets SIGPIPE.
mapfile -t many < <(seq -f 'v0.0.%.0f' 20000)
expect v3.1.0-beta.1 "v3.1.0-beta.1" "${many[@]}"

if bash "$SCRIPT" </dev/null >/dev/null 2>&1; then
  fail "a missing tag argument should fail"
fi

echo "image-tags fixtures passed"
