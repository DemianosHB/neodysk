#!/usr/bin/env bash
# test-postgres-test-filter.sh -- fixtures for postgres-test-filter.sh: integration test files,
# shared test helpers, unit-test modules and crate roots map to the right nextest filters, and
# a tree without any Postgres test fails instead of selecting nothing.

set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
SCRIPT="$ROOT/.github/scripts/postgres-test-filter.sh"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$TMP/crates/db/tests/common" "$TMP/crates/db/src/repair" "$TMP/crates/app/src" "$TMP/crates/other/src"
printf '[package]\nname = "x-db"\n' > "$TMP/crates/db/Cargo.toml"
printf '[package]\nname = "app"\n' > "$TMP/crates/app/Cargo.toml"
printf '[package]\nname = "x-other"\n' > "$TMP/crates/other/Cargo.toml"
uses='let _ = std::env::var("INFINIDYSK_TEST_POSTGRES_URL");'
echo "$uses" > "$TMP/crates/db/tests/roundtrip.rs"
echo "$uses" > "$TMP/crates/db/tests/common/mod.rs"
echo "$uses" > "$TMP/crates/db/src/repair/mod.rs"
echo "$uses" > "$TMP/crates/db/src/transfer.rs"
echo "$uses" > "$TMP/crates/app/src/lib.rs"
echo 'fn untouched() {}' > "$TMP/crates/other/src/lib.rs"

out=$(bash "$SCRIPT" "$TMP")
packages=$(printf '%s\n' "$out" | sed -n 's/^packages=//p')
filter=$(printf '%s\n' "$out" | sed -n 's/^filter=//p')

[ "$packages" = "-p app -p x-db" ] || fail "packages: $packages"
for term in \
  'binary_id(app)' \
  '(package(x-db) & kind(test))' \
  'binary_id(x-db::roundtrip)' \
  '(binary_id(x-db) & test(/^repair::/))' \
  '(binary_id(x-db) & test(/^transfer::/))'; do
  case "$filter" in
    *"$term"*) ;;
    *) fail "filter lacks $term: $filter" ;;
  esac
done
case "$filter" in *other*) fail "untouched crate selected: $filter" ;; esac

# No Postgres test at all is an error, not an empty selection.
rm -rf "$TMP/crates/db" "$TMP/crates/app"
if bash "$SCRIPT" "$TMP" >/dev/null 2>&1; then
  fail "a tree without Postgres tests should fail"
fi

echo "postgres-test-filter fixtures passed"
