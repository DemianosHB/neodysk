#!/usr/bin/env bash
# check-ponytails.sh -- enforce the ponytail convention (rust/AGENTS.md): every
# `ponytail:` marker in the tree (`*.rs` and `Cargo.toml`) must link the issue that
# tracks its removal, and a pull request must not add a marker without such a link.
#
# Usage: check-ponytails.sh [root]   (root defaults to the repository root; the test
# passes a fixture tree)

set -euo pipefail

ROOT=${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}

fail=0

# Every marker in the tree names its tracking issue, on its own line or the next one.
while IFS=: read -r file line text; do
  next=$(sed -n "$((line + 1))p" "$file")
  if ! grep -q '#[0-9]' <<<"$text $next"; then
    echo "FAIL: $file:$line: ponytail: marker without an issue link: $text" >&2
    fail=1
  fi
done < <(grep -rn "ponytail:" "$ROOT/rust" --include="*.rs" --include="Cargo.toml" 2>/dev/null || true)

# On a pull request, no added line introduces an unlinked marker; the link may sit on
# the next added line. HEAD is the merge commit: the head branch itself is not checked
# out on the runner.
base=${GITHUB_BASE_REF:-}
if [[ -n "$base" && -n "${GITHUB_HEAD_REF:-}" ]]; then
  git -C "$ROOT" diff --unified=1 "origin/$base...HEAD" -- 'rust/*.rs' 'rust/Cargo.toml' 'rust/fuzz/Cargo.toml' 2>/dev/null \
    | awk '
      /^\+.*ponytail:/ {
        line = $0
        if (getline nxt > 0 && nxt ~ /^\+/) line = line " " nxt
        if (line !~ /#[0-9]/) {
          print "FAIL: added ponytail: marker without an issue link: " line > "/dev/stderr"
          fail = 1
        }
      }
      END { exit fail ? 1 : 0 }
    ' || fail=1
fi

if [[ $fail -ne 0 ]]; then
  echo "Every ponytail: marker must name its tracking issue as (#NN)." >&2
fi
exit $fail
