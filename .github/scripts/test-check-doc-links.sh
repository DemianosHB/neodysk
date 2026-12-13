#!/usr/bin/env bash
# test-check-doc-links.sh -- fixtures for check-doc-links.py: a clean tree passes, and a
# missing wiki page, a missing heading, a repository path in a wiki page and a missing
# file each fail with their own message.

set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
SCRIPT="$ROOT/.github/scripts/check-doc-links.py"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

mkdir -p "$TMP/rust/docs" "$TMP/rust/fuzz"
WIKI=https://github.com/DemianosHB/neodysk/wiki

write_clean() {
  printf '# Home\n\nSee [Quick start](Quick-Start#first-run) and [below](#links).\n\n## Links\n\n`[not a link](Nowhere)`\n' > "$TMP/rust/docs/Home.md"
  printf '# Quick start\n\n## First run\n\nBack [home](Home). Code: [fuzz](https://github.com/DemianosHB/neodysk/tree/rust/rust/fuzz)\n' > "$TMP/rust/docs/Quick-Start.md"
  printf '# Repo\n\n[wiki](%s/Quick-Start#first-run) · [fuzz](rust/fuzz) · [docs](rust/docs/Home.md#links)\n' "$WIKI" > "$TMP/README.md"
}

expect_fail() {
  local what=$1 message=$2
  if python3 "$SCRIPT" "$TMP" > "$TMP/out" 2>/dev/null; then
    echo "FAIL: $what should fail" >&2
    exit 1
  fi
  grep -q "$message" "$TMP/out" || {
    echo "FAIL: $what: message '$message' missing" >&2
    cat "$TMP/out" >&2
    exit 1
  }
}

write_clean
python3 "$SCRIPT" "$TMP" >/dev/null 2>&1 || {
  echo "FAIL: clean tree should pass" >&2
  python3 "$SCRIPT" "$TMP" >&2 || true
  exit 1
}

write_clean
printf '\n[gone](Missing-Page)\n' >> "$TMP/rust/docs/Home.md"
expect_fail "missing wiki page" "no wiki page 'Missing-Page'"

write_clean
printf '\n[gone](Quick-Start#second-run)\n' >> "$TMP/rust/docs/Home.md"
expect_fail "missing heading" "no heading #second-run"

write_clean
printf '\n[path](../fuzz)\n' >> "$TMP/rust/docs/Home.md"
expect_fail "repository path in a wiki page" "does not resolve in the wiki"

write_clean
printf '\n[gone](rust/nothing.md)\n[page](%s/Nope)\n' "$WIKI" >> "$TMP/README.md"
expect_fail "missing file" "rust/nothing.md does not exist"
expect_fail "missing wiki page from the README" "no wiki page 'Nope'"

write_clean
mkdir -p "$TMP/rust/ui/src/pages"
printf 'const help = "%s/Old-Page";\n' "$WIKI" > "$TMP/rust/ui/src/pages/setup.tsx"
expect_fail "wiki URL in the UI" "rust/ui/src/pages/setup.tsx:1"
rm -rf "$TMP/rust/ui"

echo "check-doc-links fixtures pass"
