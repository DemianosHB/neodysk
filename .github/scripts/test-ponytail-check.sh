#!/usr/bin/env bash
# test-ponytail-check.sh -- fixtures for check-ponytails.sh: a linked marker passes, an
# unlinked one fails, and the PR-diff branch is skipped without GITHUB_BASE_REF.

set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
SCRIPT="$ROOT/.github/scripts/check-ponytails.sh"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

unset GITHUB_BASE_REF GITHUB_HEAD_REF

mkdir -p "$TMP/rust/crates/x/src"

# A linked marker passes.
printf '// ponytail: ceiling here. (#74)\nfn a() {}\n' > "$TMP/rust/crates/x/src/lib.rs"
if ! bash "$SCRIPT" "$TMP"; then
  echo "FAIL: linked marker should pass" >&2
  exit 1
fi

# An unlinked marker fails.
printf '// ponytail: ceiling here.\nfn a() {}\n' > "$TMP/rust/crates/x/src/lib.rs"
if bash "$SCRIPT" "$TMP" 2>"$TMP/err"; then
  echo "FAIL: unlinked marker should fail" >&2
  exit 1
fi
grep -q "without an issue link" "$TMP/err" || {
  echo "FAIL: error message missing" >&2
  exit 1
}

# A tree without markers passes.
printf 'fn a() {}\n' > "$TMP/rust/crates/x/src/lib.rs"
if ! bash "$SCRIPT" "$TMP"; then
  echo "FAIL: marker-free tree should pass" >&2
  exit 1
fi

# A linked marker in a Cargo.toml passes.
printf '# ponytail: ceiling here. (#74)\n[package]\nname = "x"\n' > "$TMP/rust/Cargo.toml"
if ! bash "$SCRIPT" "$TMP"; then
  echo "FAIL: linked Cargo.toml marker should pass" >&2
  exit 1
fi

# An unlinked marker in a Cargo.toml fails.
printf '# ponytail: ceiling here.\n[package]\nname = "x"\n' > "$TMP/rust/Cargo.toml"
if bash "$SCRIPT" "$TMP" 2>"$TMP/err"; then
  echo "FAIL: unlinked Cargo.toml marker should fail" >&2
  exit 1
fi
grep -q "without an issue link" "$TMP/err" || {
  echo "FAIL: error message missing" >&2
  exit 1
}

echo "check-ponytails.sh fixtures pass"
