#!/usr/bin/env bash
# test-upstream-check.sh -- fixtures for upstream-check.sh: unit tests for the pure
# functions plus end-to-end runs against a stubbed `gh` (no network, no real issues).

set -euo pipefail

export TZ=UTC
export GH_TOKEN=dummy
export UPSTREAM_CHECK_RETRY_DELAY=0

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
SCRIPT="$ROOT/.github/scripts/upstream-check.sh"
TMP=$(mktemp -d)
trap '[[ -n "${KEEP_TMP:-}" ]] || rm -rf "$TMP"' EXIT

# Fixture SHAs (40 hex chars each).
C_NA="2222222211111111000000009999999988888888"
C_FEAT="aaaaaaaabbbbbbbbccccccccddddddddeeeeeeee"
C_PORTED="7777777766666666555555554444444433333333"
C_FIX="1111111122222222333333334444444455555555"
C_TRACKED="9999999988888888777777776666666655555555"
C_CHORE="abcdefabcdefabcdefabcdefabcdefabcdefabcd"
# Older than the re-check window of every run below: must never be filed.
C_OLD="dddddddd00000000111111112222222233333333"

assert_eq() { # <expected> <actual> <what>
  if [[ "$1" != "$2" ]]; then
    echo "FAIL: $3: expected '$1', got '$2'" >&2
    exit 1
  fi
}
assert_grep() { # <pattern> <file> <what>
  if ! grep -qF -- "$1" "$2"; then
    echo "FAIL: $3: '$1' not found in $2" >&2
    exit 1
  fi
}
assert_no_grep() { # <pattern> <file> <what>
  if grep -qF -- "$1" "$2"; then
    echo "FAIL: $3: '$1' unexpectedly found in $2" >&2
    exit 1
  fi
}

# ---------------------------------------------------------------- unit tests
# shellcheck source=upstream-check.sh
source "$SCRIPT"

assert_eq "feat" "$(type_of 'feat(api)!: support headless deployment (#1970)')" "type_of feat!"
assert_eq "fix" "$(type_of 'fix(deps): Bump qs (#1999)')" "type_of fix(scope)"
assert_eq "chore" "$(type_of 'chore(ci): tweak the pipeline')" "type_of chore"
assert_eq "" "$(type_of 'Merge pull request #5 from someone/branch')" "type_of merge"
assert_eq "" "$(type_of 'no conventional prefix here')" "type_of plain"

assert_eq "deps" "$(scope_of 'chore(deps): bump simd-yenc to 0.2.0 (#2148)')" "scope_of deps"
assert_eq "ui" "$(scope_of 'fix(ui)!: rewrite the queue table (#2044)')" "scope_of breaking"
assert_eq "" "$(scope_of 'fix: no scope here (#2000)')" "scope_of none"
assert_eq "" "$(scope_of 'no conventional prefix here')" "scope_of plain"

if ! is_dep_bump chore deps; then echo "FAIL: chore(deps) is not a dep bump" >&2; exit 1; fi
if ! is_dep_bump build deps-dev; then echo "FAIL: build(deps-dev) is not a dep bump" >&2; exit 1; fi
if is_dep_bump chore ci; then echo "FAIL: chore(ci) counted as a dep bump" >&2; exit 1; fi
if is_dep_bump feat deps; then echo "FAIL: feat(deps) counted as a dep bump" >&2; exit 1; fi
if ! is_dep_bump fix deps; then echo "FAIL: fix(deps) is not a dep bump" >&2; exit 1; fi

if ! is_revert 'Revert "feat(ui): add a page (#2300)" (#2310)'; then echo "FAIL: GitHub revert subject" >&2; exit 1; fi
if ! is_revert 'revert(ui): drop the page (#2310)'; then echo "FAIL: conventional revert subject" >&2; exit 1; fi
if is_revert 'fix(ui): revert button is back (#2311)'; then echo "FAIL: a fix is not a revert" >&2; exit 1; fi
assert_eq "2300" "$(reverted_pr 'Revert "feat(ui): add a page (#2300)" (#2310)' '')" "reverted_pr from the subject"
assert_eq "2300" "$(reverted_pr 'revert(ui): drop the page (#2310)' 'Reverts test/up#2300')" "reverted_pr from the message"
assert_eq "" "$(reverted_pr 'revert(ui): drop the page (#2310)' '')" "reverted_pr unknown"

# already_ported: only the subject of a port or its `Upstream:` trailer counts.
hist="$TMP/history"
git init -q "$hist"
hist_commit() { git -C "$hist" -c user.name=T -c user.email=t@example.com -c commit.gpgsign=false commit -q --allow-empty "$@"; }
hist_commit -m "fix(a): one (#2281) (#1106)"
hist_commit -m "fix(b): two" -m "Not included: upstream #2295, and see aaaabbbbccccddddaaaabbbbccccddddaaaabbbb."
hist_commit -m "fix(c): three" -m "* fix(c): three

Upstream: #2296, #2297"
hist_commit -m "fix(d): four" -m "Upstream: \`bbbbccccdd\`"
ported() { (cd "$hist" && already_ported "$1" "$2"); }
NOSHA="0123456789012345678901234567890123456789"
for n in 2281 2296 2297; do
  if ! ported "$NOSHA" "$n"; then echo "FAIL: #$n is ported" >&2; exit 1; fi
done
if ! ported "bbbbccccddddaaaabbbbccccddddaaaabbbbcccc" ""; then echo "FAIL: SHA trailer is a port" >&2; exit 1; fi
if ported "aaaabbbbccccddddaaaabbbbccccddddaaaabbbb" "2295"; then echo "FAIL: a mere mention counted as ported" >&2; exit 1; fi
if ported "$NOSHA" "228"; then echo "FAIL: #228 matched #2281" >&2; exit 1; fi
if ported "$NOSHA" "229"; then echo "FAIL: #229 matched #2296" >&2; exit 1; fi

if ! type_allowed perf; then echo "FAIL: perf is not an allowed type" >&2; exit 1; fi
if type_allowed chore; then echo "FAIL: plain chore counted as an allowed type" >&2; exit 1; fi

assert_eq "1974" "$(pr_number_of 'fix(mount): waits for old container (#1974)')" "pr_number_of"
assert_eq "" "$(pr_number_of 'feat(queue): brand new thing')" "pr_number_of none"
assert_eq "" "$(pr_number_of 'fix: mentions (#12) mid-sentence')" "pr_number_of not trailing"

# map_files against a fixture fork tree.
fork="$TMP/fork"
mkdir -p "$fork/rust/crates/queue/src" "$fork/rust/crates/stream/src" \
         "$fork/rust/crates/nntp/src" "$fork/rust/ui" "$fork/rust/docs"
: > "$fork/rust/crates/queue/src/import.rs"
: > "$fork/rust/crates/stream/src/lib.rs"
: > "$fork/rust/crates/nntp/src/client.rs"
: > "$fork/rust/ui/package.json"
: > "$fork/rust/docs/README.md"
printf 'vendored from upstream main at `0000000011111111222222223333333344444444`\n' > "$fork/rust/PORTING.md"

cd "$fork"
printf '%s\n' "crates/queue/src/import.rs" "crates/stream/src/new.rs" \
  ".github/workflows/helm.yml" "Cargo.toml" | map_files > "$TMP/mapped.out"
cat > "$TMP/mapped.expected" <<'EOF'
counterpart	rust/crates/queue/src/import.rs
area	rust/crates/stream/src
miss	.github/workflows/helm.yml
miss	Cargo.toml
EOF
diff -u "$TMP/mapped.expected" "$TMP/mapped.out"

# choose_base picks the newest upstream commit referenced by a tracked issue.
tmp="$TMP/unit"
mkdir -p "$tmp"
printf '%s\n- Upstream commit: `%s` (`99999999`, 2026-11-30)\n' "x" "$C_TRACKED" > "$tmp/issues-text.txt"
collect_tracked
cat > "$tmp/commits.tsv" <<EOF
$C_NA	2026-12-02T10:00:00Z	feat(ci): helm chart only (#2002)
$C_FEAT	2026-12-01T12:00:00Z	feat(queue): brand new queue thing (#2001)
$C_PORTED	2026-12-01T09:00:00Z	fix(nntp): already ported here (#1998)
$C_FIX	2026-11-30T20:00:00Z	fix(stream): broken stream (#2000)
$C_TRACKED	2026-11-30T07:00:00Z	fix(deps): Bump qs (#1999)
$C_CHORE	2026-11-29T07:00:00Z	chore(ci): tweak the pipeline
EOF
base="$(choose_base)"
assert_eq "$C_TRACKED	2026-11-30T07:00:00Z" "$base" "choose_base"
echo "unrelated" > "$tmp/tracked.txt"
if choose_base >/dev/null 2>&1; then echo "FAIL: choose_base matched unrelated sha" >&2; exit 1; fi
cd "$ROOT"

# ------------------------------------------------------------- e2e fixtures
FIX="$TMP/fixtures"
mkdir -p "$FIX/bin"

cat > "$FIX/labels.json" <<'EOF'
[{"name": "upstream"}, {"name": "bug"}]
EOF

cat > "$FIX/issues-tracked.json" <<EOF
[
  {
    "number": 135,
    "title": "[rust] upstream: fix(deps): Bump qs (#1999)",
    "body": "Cherry-pick candidate from upstream infinidysk/infinidysk \`main\`.\n\n- Upstream commit: \`$C_TRACKED\` (\`99999999\`, 2026-11-30)\n- Subject: fix(deps): Bump qs (#1999)"
  }
]
EOF

cat > "$FIX/issues-open.json" <<'EOF'
[
  {"number": 108, "title": "[rust] upstream(main): cherry-pick candidates since 7e5e713c (2.x split)"}
]
EOF

commit_json() { # <sha> <date> <message>
  jq -n --arg sha "$1" --arg date "$2" --arg msg "$3" \
    '{sha: $sha, commit: {committer: {date: $date}, message: $msg}}'
}
{
  commit_json "$C_NA" "2026-12-02T10:00:00Z" "feat(ci): helm chart only (#2002)"
  commit_json "$C_FEAT" "2026-12-01T12:00:00Z" "feat(queue): brand new queue thing (#2001)"
  commit_json "$C_PORTED" "2026-12-01T09:00:00Z" "fix(nntp): already ported here (#1998)"
  commit_json "$C_FIX" "2026-11-30T20:00:00Z" "fix(stream): broken stream (#2000)"
  commit_json "$C_TRACKED" "2026-11-30T07:00:00Z" "fix(deps): Bump qs from 6.16.0 to 6.17.1 (#1999)"
  commit_json "$C_CHORE" "2026-11-29T07:00:00Z" "chore(ci): tweak the pipeline"
  commit_json "$C_OLD" "2026-11-10T10:00:00Z" "feat(queue): ancient candidate outside the re-check window (#1900)"
} | jq -s '.' > "$FIX/commits-p1.json"
echo '[]' > "$FIX/commits-p2.json"

printf '{"files": [{"filename": "crates/stream/src/new.rs"}, {"filename": "docs/guide.md"}]}' > "$FIX/files-$C_FIX.json"
printf '{"files": [{"filename": "crates/queue/src/import.rs"}, {"filename": "ui/package.json"}]}' > "$FIX/files-$C_FEAT.json"
printf '{"files": [{"filename": "crates/nntp/src/client.rs"}]}' > "$FIX/files-$C_PORTED.json"
printf '{"files": [{"filename": ".github/workflows/helm.yml"}, {"filename": "deploy/helm/values.yaml"}]}' > "$FIX/files-$C_NA.json"
printf '{"files": [{"filename": "crates/queue/src/import.rs"}]}' > "$FIX/files-$C_OLD.json"
# An ignored type with a tiny diff stays ignored.
printf '{"files": [{"filename": "crates/nntp/src/client.rs", "additions": 5, "deletions": 3}]}' > "$FIX/files-$C_CHORE.json"

# Stubbed gh: serves the fixtures above, records issue create/comment calls.
cat > "$FIX/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -uo pipefail
jq_filter=""
rest=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --jq) jq_filter="$2"; shift 2 ;;
    *) rest+=("$1"); shift ;;
  esac
done
run_jq() {
  if [[ -n "$jq_filter" ]]; then jq -r "$jq_filter"; else cat; fi
}
case "${rest[0]:-}" in
  label)
    run_jq < "$GH_FIXTURES/labels.json" ;;
  issue)
    case "${rest[1]:-}" in
      list)
        jq -s '(.[0] | map({state: "CLOSED"} + .)) + (.[1] | map({state: "OPEN", body: ""} + .))' \
          "$GH_FIXTURES/issues-tracked.json" "$GH_FIXTURES/issues-open.json" | run_jq ;;
      edit)
        printf '%s\n' "${rest[*]}" >> "$GH_FIXTURES/edited.txt"
        cp "${rest[-1]}" "$GH_FIXTURES/edited-body.md" ;;
      create)
        n=$(cat "$GH_FIXTURES/counter" 2>/dev/null || echo 0); n=$((n + 1)); echo "$n" > "$GH_FIXTURES/counter"
        if [[ -n "${GH_FAIL_CREATE:-}" && "${rest[*]}" == *"$GH_FAIL_CREATE"* ]]; then
          echo "stub gh: create refused" >&2; exit 1
        fi
        printf '%s\n' "${rest[*]}" >> "$GH_FIXTURES/created.txt"
        prev=""
        for a in "${rest[@]}"; do
          if [[ "$prev" == "--body-file" ]]; then
            mkdir -p "$GH_FIXTURES/bodies"; cp "$a" "$GH_FIXTURES/bodies/$n.md"
          fi
          prev="$a"
        done
        echo "https://github.com/test/fork/issues/$((899 + n))" ;;
      comment)
        printf '%s\n' "${rest[*]}" >> "$GH_FIXTURES/comments.txt"
        cp "${rest[-1]}" "$GH_FIXTURES/comment-body.md" ;;
      *) echo "stub gh: unexpected issue call: ${rest[*]}" >&2; exit 3 ;;
    esac ;;
  api)
    url="${rest[1]:-}"
    if [[ -n "${GH_FAIL_API:-}" && "$url" == *"$GH_FAIL_API"* ]]; then
      echo x >> "$GH_FIXTURES/api-failures.txt"
      if (( $(wc -l < "$GH_FIXTURES/api-failures.txt") <= ${GH_FAIL_TIMES:-999} )); then
        echo "stub gh: HTTP 502" >&2; exit 1
      fi
    fi
    case "$url" in
      "repos/test/up/commits?sha=main&per_page=100&page=1") run_jq < "$GH_FIXTURES/commits-p1.json" ;;
      "repos/test/up/commits?sha=main"*) run_jq < "$GH_FIXTURES/commits-p2.json" ;;
      "repos/test/up/commits/"*)
        sha="${url##*/}"
        run_jq < "$GH_FIXTURES/files-$sha.json" ;;
      "repos/test/up/pulls/"*)
        f="$GH_FIXTURES/pull-${url##*/}.json"
        if [[ -e "$f" ]]; then run_jq < "$f"; else echo '{"body": null}' | run_jq; fi ;;
      *) echo "stub gh: unexpected api call: $url" >&2; exit 3 ;;
    esac ;;
  *) echo "stub gh: unexpected call: ${rest[*]}" >&2; exit 3 ;;
esac
STUB
chmod +x "$FIX/bin/gh"

# The fixture fork is a git repo whose history already ported upstream #1998.
cd "$fork"
git init -q
git config user.email test@example.com
git config user.name Test
git config commit.gpgsign false
git add -A
git commit -q -m "fix(nntp): port of upstream #1998"
cd "$ROOT"

run_check() { # <logfile> <summary-file> [extra args...]
  local logf="$1" sumf="$2"; shift 2
  env PATH="$FIX/bin:$PATH" GH_TOKEN=dummy GH_FIXTURES="$FIX" \
    UPSTREAM_CHECK_ROOT="$fork" GITHUB_STEP_SUMMARY="$sumf" \
    bash "$SCRIPT" --repo test/fork --upstream test/up "$@" >"$logf" 2>&1
}

# Dry run: nothing is created, the plan is logged.
run_check "$TMP/dry.log" "$TMP/summary-dry.md" --dry-run
assert_grep "base: already tracked upstream commit $C_TRACKED (2026-11-30T07:00:00Z)" "$TMP/dry.log" "dry base"
assert_grep "DRY-RUN: would create issue: [rust] upstream: fix(stream): broken stream (#2000)" "$TMP/dry.log" "dry fix issue"
assert_grep "DRY-RUN: would create issue: [rust] upstream: feat(queue): brand new queue thing (#2001)" "$TMP/dry.log" "dry feat issue"
assert_grep "skip (already ported): 7777777766 fix(nntp): already ported here (#1998)" "$TMP/dry.log" "dry ported skip"
assert_grep "skip (no fork counterpart: .github/workflows/helm.yml, deploy/helm/values.yaml): 2222222211 feat(ci): helm chart only (#2002)" "$TMP/dry.log" "dry na skip"
assert_grep "- issues filed: 2 (DRY-RUN, nothing created)" "$TMP/summary-dry.md" "dry summary count"
assert_grep "- substantive commits behind an ignored type (>= 500 net code lines): 0" "$TMP/summary-dry.md" "dry substantive count"
assert_no_grep "tweak the pipeline" "$TMP/dry.log" "dry ignored chore(ci)"
if [[ -e "$FIX/created.txt" ]]; then echo "FAIL: dry run created issues" >&2; exit 1; fi

# Real run: two issues are created (oldest candidate first), one bulk comment.
rm -f "$FIX/created.txt" "$FIX/comments.txt" "$FIX/counter"
run_check "$TMP/real.log" "$TMP/summary-real.md"
assert_grep "created issue #900: [rust] upstream: fix(stream): broken stream (#2000)" "$TMP/real.log" "real fix issue"
assert_grep "created issue #901: [rust] upstream: feat(queue): brand new queue thing (#2001)" "$TMP/real.log" "real feat issue"
assert_grep "- issues filed: 2" "$TMP/summary-real.md" "real summary count"
assert_eq "2" "$(wc -l < "$FIX/created.txt")" "created issue count"
assert_grep "issue create --repo test/fork --title [rust] upstream: fix(stream): broken stream (#2000)" "$FIX/created.txt" "created title fix"
assert_grep "issue create --repo test/fork --title [rust] upstream: feat(queue): brand new queue thing (#2001)" "$FIX/created.txt" "created title feat"
assert_eq "1" "$(wc -l < "$FIX/comments.txt")" "bulk comment count"
assert_grep "issue comment 108 --repo test/fork" "$FIX/comments.txt" "bulk comment target"

# The filed issue bodies follow the manual candidate format.
assert_grep "- Upstream PR: <https://github.com/test/up/pull/2000>" "$FIX/bodies/1.md" "body pr link"
assert_grep "- Upstream commit: \`$C_FIX\` (\`1111111122\`, 2026-11-30)" "$FIX/bodies/1.md" "body commit"
assert_grep "- Files affected in this fork (under \`rust/\`): no direct counterpart yet; touches existing fork area(s): rust/crates/stream/src, rust/docs" "$FIX/bodies/1.md" "body areas"
assert_grep "- Bulk tracking issue: #108" "$FIX/bodies/1.md" "body bulk"
assert_no_grep "git apply" "$FIX/bodies/1.md" "body has no mechanical apply recipe"
assert_grep "Port the **behavior**, not the patch" "$FIX/bodies/1.md" "body port rule"
assert_grep "\`Upstream: #2000\`" "$FIX/bodies/1.md" "body trailer"
assert_grep "--label upstream --label bug" "$FIX/created.txt" "fix label"
assert_grep "--label upstream --label enhancement" "$FIX/created.txt" "feat label"
assert_grep "- Files affected in this fork (under \`rust/\`): \`rust/crates/queue/src/import.rs\`, \`rust/ui/package.json\`" "$FIX/bodies/2.md" "body counterparts"
assert_grep "- Upstream commit: \`$C_FEAT\`" "$FIX/bodies/2.md" "body feat commit"

# Re-run once the two new SHAs are tracked: nothing new is filed (dedupe via base).
cat > "$FIX/issues-tracked.json" <<EOF
[
  {
    "number": 135,
    "title": "[rust] upstream: fix(deps): Bump qs (#1999)",
    "body": "- Upstream commit: \`$C_TRACKED\` (\`99999999\`, 2026-11-30)"
  },
  {
    "number": 136,
    "title": "[rust] upstream: fix(stream): broken stream (#2000)",
    "body": "- Upstream commit: \`$C_FIX\` (\`1111111122\`, 2026-11-30)"
  },
  {
    "number": 137,
    "title": "[rust] upstream: feat(queue): brand new queue thing (#2001)",
    "body": "- Upstream commit: \`$C_FEAT\` (\`aaaaaaaaaa\`, 2026-12-01)"
  },
  {
    "number": 138,
    "title": "[rust] upstream: feat(ci): helm chart only (#2002)",
    "body": "- Upstream commit: \`$C_NA\` (\`2222222211\`, 2026-12-02)"
  }
]
EOF
rm -f "$FIX/created.txt" "$FIX/comments.txt" "$FIX/counter"
run_check "$TMP/again.log" "$TMP/summary-again.md" --dry-run
assert_grep "base: already tracked upstream commit $C_NA (2026-12-02T10:00:00Z)" "$TMP/again.log" "dedupe base"
assert_grep "- issues filed: 0 (DRY-RUN, nothing created)" "$TMP/summary-again.md" "dedupe count"
# A commit older than the base minus --lookback-days is never re-offered.
assert_no_grep "#1900" "$TMP/dry.log" "candidate outside the re-check window (dry)"
assert_no_grep "#1900" "$TMP/real.log" "candidate outside the re-check window (real)"

# ------------------------------------------- re-check below the base, wider types
# Regression fixtures for upstream #2148 (chore(deps), lost to the type filter) and
# for the five feat/fix commits the base skipped when issue #132 was edited and
# moved the watermark past them: a commit below the base but inside the re-check
# window has to be filed, and perf/dependency bumps have to pass the type filter.
FIX2="$TMP/fixtures2"
mkdir -p "$FIX2"
cp "$FIX/labels.json" "$FIX2/labels.json"
echo '[]' > "$FIX2/commits-p2.json"
cat > "$FIX2/issues-open.json" <<'EOF'
[
  {"number": 108, "title": "[rust] upstream(main): cherry-pick candidates since 7e5e713c (2.x split)"}
]
EOF

C_JUMP="aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111"
C_CI="bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222"
C_CIDEPS="eeee5555eeee5555eeee5555eeee5555eeee5555"
C_DEPSDEV="ffff6666ffff6666ffff6666ffff6666ffff6666"
C_DEPS="dddd7777dddd7777dddd7777dddd7777dddd7777"
C_LOST="cccc8888cccc8888cccc8888cccc8888cccc8888"
C_FEATCHORE="aaaa9999aaaa9999aaaa9999aaaa9999aaaa9999"
C_SPLIT="bbbb0000bbbb0000bbbb0000bbbb0000bbbb0000"
C_RELEASE="cccc1111cccc1111cccc1111cccc1111cccc1111"

cat > "$FIX2/issues-tracked.json" <<EOF
[
  {
    "number": 500,
    "title": "[rust] upstream: fix(api): a tracked fix above everything else (#2200)",
    "body": "- Upstream commit: \`$C_JUMP\` (\`${C_JUMP:0:8}\`, 2026-12-02)"
  }
]
EOF

{
  commit_json "$C_JUMP" "2026-12-02T10:00:00Z" "fix(api): a tracked fix above everything else (#2200)"
  commit_json "$C_SPLIT" "2026-12-01T16:00:00Z" "chore(db): split lib.rs into one module per domain (#2060)"
  commit_json "$C_RELEASE" "2026-12-01T15:00:00Z" "chore(main): release 2.1.0 (#2044)"
  commit_json "$C_FEATCHORE" "2026-12-01T14:00:00Z" "chore(stream): read files made of several encrypted archive pieces (#2068)"
  commit_json "$C_CI" "2026-12-01T13:00:00Z" "chore(ci): stabilize caches (#2150)"
  commit_json "$C_CIDEPS" "2026-12-01T12:00:00Z" "chore(deps): Bump actions/setup-node (#2112)"
  commit_json "$C_DEPSDEV" "2026-12-01T11:00:00Z" "chore(deps-dev): Bump prettier (#2118)"
  commit_json "$C_DEPS" "2026-12-01T10:00:00Z" "chore(deps): bump simd-yenc to 0.2.0 (#2148)"
  commit_json "$C_LOST" "2026-11-28T10:00:00Z" "perf(stream): read a loading segment with less CPU (#2043)"
  commit_json "$C_OLD" "2026-11-10T10:00:00Z" "feat(queue): ancient candidate outside the re-check window (#1900)"
} | jq -s '.' > "$FIX2/commits-p1.json"

printf '{"files": [{"filename": "ui/package.json"}]}' > "$FIX2/files-$C_DEPS.json"
printf '{"files": [{"filename": "ui/package.json"}]}' > "$FIX2/files-$C_DEPSDEV.json"
printf '{"files": [{"filename": ".github/workflows/ci.yml"}]}' > "$FIX2/files-$C_CIDEPS.json"
printf '{"files": [{"filename": "crates/nntp/src/client.rs"}]}' > "$FIX2/files-$C_CI.json"
printf '{"files": [{"filename": "crates/stream/src/lib.rs"}]}' > "$FIX2/files-$C_LOST.json"
printf '{"files": [{"filename": "crates/queue/src/import.rs"}]}' > "$FIX2/files-$C_OLD.json"
# A real feature behind a chore type: nets 1146 code lines, so it is a candidate.
printf '{"files": [{"filename": "crates/stream/src/lib.rs", "additions": 1371, "deletions": 225}]}' > "$FIX2/files-$C_FEATCHORE.json"
# A module split moves lines around: nets 175, so it stays ignored.
printf '{"files": [{"filename": "crates/stream/src/lib.rs", "additions": 3757, "deletions": 3582}]}' > "$FIX2/files-$C_SPLIT.json"
# A release chore only churns lockfiles and a version line: nets 0 once the lockfile
# is excluded, so it stays ignored.
printf '{"files": [{"filename": "Cargo.lock", "additions": 4000, "deletions": 3000}, {"filename": "Cargo.toml", "additions": 5, "deletions": 5}]}' > "$FIX2/files-$C_RELEASE.json"

run_check2() { # <logfile> <summary-file>
  local logf="$1" sumf="$2"
  env PATH="$FIX/bin:$PATH" GH_TOKEN=dummy GH_FIXTURES="$FIX2" \
    UPSTREAM_CHECK_ROOT="$fork" GITHUB_STEP_SUMMARY="$sumf" \
    bash "$SCRIPT" --repo test/fork --upstream test/up \
    >"$logf" 2>&1
}

run_check2 "$TMP/recheck.log" "$TMP/summary-recheck.md"
assert_grep "base: already tracked upstream commit $C_JUMP (2026-12-02T10:00:00Z)" "$TMP/recheck.log" "recheck base"
assert_grep "window: commits since 2026-11-18T10:00:00Z" "$TMP/recheck.log" "recheck window"
assert_grep "created issue #900: [rust] upstream: perf(stream): read a loading segment with less CPU (#2043)" "$TMP/recheck.log" "recheck filed below the base"
assert_grep "dependency rollup: chore(deps): bump simd-yenc to 0.2.0 (#2148)" "$TMP/recheck.log" "recheck filed chore(deps)"
assert_grep "dependency rollup: chore(deps-dev): Bump prettier (#2118)" "$TMP/recheck.log" "recheck filed chore(deps-dev)"
assert_no_grep "#2150" "$TMP/recheck.log" "recheck ignored chore(ci)"
assert_no_grep "#1900" "$TMP/recheck.log" "recheck skipped below the window"
# Real behaviour behind a chore type is a candidate; a module split and a release
# chore are not, because they only move lines around.
assert_grep "substantive (ignored type chore, 1146 net code lines): ${C_FEATCHORE:0:10}" "$TMP/recheck.log" "recheck substantive chore"
assert_grep "created issue #901: [rust] upstream: chore(stream): read files made of several encrypted archive pieces (#2068)" "$TMP/recheck.log" "recheck filed substantive chore"
assert_no_grep "#2060" "$TMP/recheck.log" "recheck ignored module split"
assert_no_grep "#2044" "$TMP/recheck.log" "recheck ignored release chore"
assert_grep "- re-checked below the base (--lookback-days 14): 5" "$TMP/summary-recheck.md" "recheck summary count"
assert_grep "- substantive commits behind an ignored type (>= 500 net code lines): 1" "$TMP/summary-recheck.md" "recheck substantive count"
assert_grep "- issues filed: 2" "$TMP/summary-recheck.md" "recheck filed count"
assert_grep "- dependency bumps added to the rollup issue: 2" "$TMP/summary-recheck.md" "recheck rollup count"
assert_eq "3" "$(wc -l < "$FIX2/created.txt")" "recheck created issue count (2 issues and the rollup)"
# Oldest first: the commit lost below the base leads, the dependency bumps follow.
assert_eq "[rust] upstream: perf(stream): read a loading segment with less CPU (#2043)" \
  "$(sed -n '1p' "$FIX2/created.txt" | sed 's/.*--title //; s/ --body-file.*//')" "recheck filing order"

# The same run again, with the three new SHAs tracked: nothing is filed twice.
cat > "$FIX2/issues-tracked.json" <<EOF
[
  {"number": 500, "title": "[rust] upstream: fix(api): a tracked fix above everything else (#2200)",
   "body": "- Upstream commit: \`$C_JUMP\` (\`${C_JUMP:0:8}\`, 2026-12-02)"},
  {"number": 501, "title": "[rust] upstream: perf(stream): read a loading segment with less CPU (#2043)",
   "body": "- Upstream commit: \`$C_LOST\` (\`${C_LOST:0:8}\`, 2026-11-28)"},
  {"number": 502, "title": "[rust] upstream: chore(deps): bump simd-yenc to 0.2.0 (#2148)",
   "body": "- Upstream commit: \`$C_DEPS\` (\`${C_DEPS:0:8}\`, 2026-12-01)"},
  {"number": 503, "title": "[rust] upstream: chore(deps-dev): Bump prettier (#2118)",
   "body": "- Upstream commit: \`$C_DEPSDEV\` (\`${C_DEPSDEV:0:8}\`, 2026-12-01)"},
  {"number": 504, "title": "[rust] upstream: chore(stream): read files made of several encrypted archive pieces (#2068)",
   "body": "- Upstream commit: \`$C_FEATCHORE\` (\`${C_FEATCHORE:0:8}\`, 2026-12-01)"}
]
EOF
rm -f "$FIX2/created.txt" "$FIX2/comments.txt" "$FIX2/counter"
run_check2 "$TMP/recheck-again.log" "$TMP/summary-recheck-again.md"
assert_grep "- issues filed: 0" "$TMP/summary-recheck-again.md" "recheck dedupe count"
if [[ -e "$FIX2/created.txt" ]]; then echo "FAIL: the re-check filed duplicates" >&2; exit 1; fi

# ------------------------------------------- cap, reverts, rollup, context, failures
FIX3="$TMP/fixtures3"
mkdir -p "$FIX3"
cp "$FIX/labels.json" "$FIX/issues-open.json" "$FIX/commits-p2.json" "$FIX3/"
S_BASE="1000000000000000000000000000000000000001"
S_REVERT="1000000000000000000000000000000000000002"
S_CVE="1000000000000000000000000000000000000003"
S_BUMP="1000000000000000000000000000000000000004"
S_OVERLAP="1000000000000000000000000000000000000005"
S_IGNORED="1000000000000000000000000000000000000006"
S_PERF="1000000000000000000000000000000000000007"
S_FOREIGN="fedcba9876fedcba9876fedcba9876fedcba9876"

cat > "$FIX3/issues-tracked.json" <<EOF
[
  {"number": 600, "state": "CLOSED", "title": "[rust] upstream: feat(ui): add a page (#2300)",
   "body": "- Upstream commit: \`$S_BASE\` (\`${S_BASE:0:10}\`, 2026-12-01)\n- Files affected in this fork (under \`rust/\`): \`rust/crates/queue/src/import.rs\`"},
  {"number": 601, "state": "OPEN", "title": "[rust] upstream: fix(queue): open neighbour (#2299)",
   "body": "- Files affected in this fork (under \`rust/\`): \`rust/crates/queue/src/import.rs\`, \`rust/ui/package.json\`"}
]
EOF
{
  commit_json "$S_REVERT" "2026-12-07T00:00:00Z" 'Revert "feat(ui): add a page (#2300)" (#2310)'
  commit_json "$S_PERF" "2026-12-06T12:00:00Z" 'perf(stream): a path like C:\new\table (#2309)'
  commit_json "$S_CVE" "2026-12-06T00:00:00Z" "fix(deps): Bump qs (#2308)"
  commit_json "$S_BUMP" "2026-12-05T00:00:00Z" "fix(deps): Bump zip from 9.9.0 to 9.10.0 (#2307)"
  commit_json "$S_OVERLAP" "2026-12-04T00:00:00Z" "fix(queue): same file as the neighbour (#2306)"
  commit_json "$S_IGNORED" "2026-12-03T00:00:00Z" "chore(test): small helper nobody lists (#2295)"
  # Ten upstream-only bumps, older than every real candidate: more than the cap below.
  for i in 0 1 2 3 4 5 6 7 8 9; do
    commit_json "20000000000000000000000000000000000000$i$i" "2026-12-02T0$i:00:00Z" "chore(deps): Bump action $i (#21$i$i)"
  done
  commit_json "$S_BASE" "2026-12-01T00:00:00Z" "feat(ui): add a page (#2300)"
} | jq -s '.' > "$FIX3/commits-p1.json"
for i in 0 1 2 3 4 5 6 7 8 9; do
  echo '{"files": [{"filename": ".github/workflows/ci.yml"}]}' > "$FIX3/files-20000000000000000000000000000000000000$i$i.json"
done
echo '{"files": [{"filename": "ui/package.json", "additions": 1, "deletions": 30}]}' > "$FIX3/files-$S_REVERT.json"
echo '{"files": [{"filename": "crates/stream/src/lib.rs", "additions": 1, "deletions": 1}]}' > "$FIX3/files-$S_PERF.json"
echo '{"files": [{"filename": "ui/package.json", "additions": 1, "deletions": 1}]}' > "$FIX3/files-$S_CVE.json"
echo '{"files": [{"filename": "ui/package.json", "additions": 1, "deletions": 1}]}' > "$FIX3/files-$S_BUMP.json"
echo '{"files": [{"filename": "crates/queue/src/import.rs", "additions": 12, "deletions": 3}, {"filename": "docs/x.svg", "additions": 100, "deletions": 0}]}' > "$FIX3/files-$S_OVERLAP.json"
echo '{"files": [{"filename": "crates/nntp/src/client.rs", "additions": 5, "deletions": 3}]}' > "$FIX3/files-$S_IGNORED.json"
echo '{"body": "Fixes CVE-2026-12345 in qs."}' > "$FIX3/pull-2308.json"
jq -n --arg sha "$S_FOREIGN" '{body: ("Why it broke.\r\n<!-- hidden\nnote -->\n~~~~\n@someone see `" + $sha[0:10] + "` and " + $sha)}' > "$FIX3/pull-2306.json"
cp -R "$FIX3" "$TMP/fixtures3-clean"

# Every run starts from its own copy of the fixtures, so nothing has to be reset.
run_check3() { # <name> [args...]; `envs` holds extra environment assignments
  local name="$1"; shift
  FIX3="$TMP/run-$name"
  cp -R "$TMP/fixtures3-clean" "$FIX3"
  env PATH="$FIX/bin:$PATH" GH_FIXTURES="$FIX3" UPSTREAM_CHECK_ROOT="$fork" \
    GITHUB_STEP_SUMMARY="$TMP/summary-$name.md" "${envs[@]}" \
    bash "$SCRIPT" --repo test/fork --upstream test/up "$@" > "$TMP/$name.log" 2>&1
}
body_of() { # <sha>: the filed body whose own commit line or rollup line names it
  local f
  f="$(grep -lF -- "$1" "$FIX3"/bodies/*.md | head -n 1)"
  if [[ -z "$f" ]]; then echo "FAIL: no issue body names $1" >&2; exit 1; fi
  printf '%s' "$f"
}

envs=(X=1)
run_check3 full --max-issues 4
# Commits without a fork counterpart do not use up --max-issues.
assert_grep "- skipped, no fork counterpart: 10" "$TMP/summary-full.md" "na count"
assert_grep "- issues filed: 4" "$TMP/summary-full.md" "cap counts filed issues"
assert_grep "- beyond --max-issues 4: 0" "$TMP/summary-full.md" "nothing deferred"
# A revert is filed and points at the issue of what it reverts.
b="$(body_of "$S_REVERT")"
assert_grep "Reverts upstream #2300, tracked in #600 (closed)" "$b" "revert link"
assert_grep "--label upstream --label revert" "$FIX3/created.txt" "revert label"
# A plain bump goes to the rollup, a security bump gets its own issue.
b="$(body_of "$S_BUMP")"
assert_grep "<!-- upstream-check:dependency-rollup -->" "$b" "rollup marker"
assert_no_grep "$S_CVE" "$b" "security bump is not in the rollup"
b="$(body_of "$S_CVE")"
assert_grep "Security-relevant" "$b" "security note"
# Triage context: diff size, overlap with open issues, the quoted PR description.
b="$(body_of "$S_OVERLAP")"
assert_grep "2 files, +112 −3" "$b" "diff total"
assert_grep "\`crates/queue/src/import.rs\` (+12 −3)" "$b" "diff per file"
assert_grep "Open issues touching the same files: #601 (\`rust/crates/queue/src/import.rs\`)" "$b" "overlap"
assert_no_grep "#600" "$b" "closed issues are not an overlap"
assert_grep "Why it broke." "$b" "pr description"
assert_no_grep "hidden" "$b" "html comments are dropped"
assert_eq "2" "$(grep -c '^~~~~' "$b")" "description cannot close its fence"
# A SHA quoted from upstream must not mark that commit as tracked.
assert_no_grep "$S_FOREIGN" "$b" "foreign full SHA"
assert_no_grep "${S_FOREIGN:0:10}" "$b" "foreign short SHA"
# The summary names ignored commits and has real line breaks.
assert_grep "chore(test): small helper nobody lists (#2295)" "$TMP/summary-full.md" "ignored listed"
assert_no_grep '))\n' "$TMP/summary-full.md" "summary line breaks"
assert_grep 'C:\new\table' "$FIX3/comment-body.md" "backslashes survive in the bulk comment"
assert_eq "5" "$(grep -c '^- \[ \]' "$FIX3/comment-body.md")" "bulk comment lines"

# The cap still holds, and what it defers is named.
run_check3 capped --max-issues 1
assert_grep "- issues filed: 1" "$TMP/summary-capped.md" "capped"
assert_grep "- beyond --max-issues 1: 3" "$TMP/summary-capped.md" "deferred count"
assert_grep "Revert \"feat(ui): add a page (#2300)\" (#2310)" "$TMP/summary-capped.md" "deferred listed"

# Dry run writes nothing.
run_check3 dry3 --dry-run
for f in created edited comments; do
  if [[ -e "$FIX3/$f.txt" ]]; then echo "FAIL: dry run wrote ($f)" >&2; exit 1; fi
done

# A temporary API error is retried; a permanent one turns the run red and files nothing.
envs=(GH_FAIL_API="commits?sha=main" GH_FAIL_TIMES=2)
run_check3 retry
assert_grep "- issues filed: 4" "$TMP/summary-retry.md" "retry succeeds"
envs=(GH_FAIL_API="commits?sha=main")
if run_check3 down; then echo "FAIL: an unreachable upstream passed" >&2; exit 1; fi
if [[ -e "$FIX3/created.txt" ]]; then echo "FAIL: filed issues without a commit list" >&2; exit 1; fi
# Half a commit list is not enough either.
envs=(GH_FAIL_API="&page=2")
if run_check3 halfdown; then echo "FAIL: a partial commit list passed" >&2; exit 1; fi
if [[ -e "$FIX3/created.txt" ]]; then echo "FAIL: filed issues from a partial commit list" >&2; exit 1; fi
# One broken commit or issue does not stop the others, but the run is red.
envs=(GH_FAIL_API="commits/$S_OVERLAP")
if run_check3 onebad; then echo "FAIL: a failed commit fetch passed" >&2; exit 1; fi
assert_grep "- issues filed: 3" "$TMP/summary-onebad.md" "others still filed"
assert_grep "- failed, retried on the next run: 1" "$TMP/summary-onebad.md" "failure counted"
envs=(GH_FAIL_CREATE="same file as the neighbour")
if run_check3 badcreate; then echo "FAIL: a failed issue create passed" >&2; exit 1; fi
assert_grep "- issues filed: 3" "$TMP/summary-badcreate.md" "others filed after a failed create"
assert_eq "1" "$(wc -l < "$FIX3/comments.txt")" "bulk comment after a failed create"

# An open rollup is extended (keeping what people wrote, CRLF included), not duplicated.
envs=(X=1)
jq '. + [{number: 700, state: "OPEN", title: "[rust] upstream: dependency bumps",
  body: "<!-- upstream-check:dependency-rollup -->\r\n- [x] old bump\r\n<!-- upstream-check:dependency-rollup-end -->\r\n\r\nmy triage note"}]' \
  "$TMP/fixtures3-clean/issues-tracked.json" > "$TMP/tracked-rollup.json"
cp "$TMP/tracked-rollup.json" "$TMP/fixtures3-clean/issues-tracked.json"
run_check3 extend
assert_grep "issue edit 700 --repo test/fork" "$FIX3/edited.txt" "rollup edited"
assert_eq "4" "$(wc -l < "$FIX3/created.txt")" "no second rollup"
assert_grep "my triage note" "$FIX3/edited-body.md" "triage note kept"
assert_grep "- [x] old bump" "$FIX3/edited-body.md" "old bump kept"
assert_eq "inside" "$(awk -v s="$S_BUMP" 'index($0, s) {n = NR} index($0, "rollup-end") {e = NR} END {print (n && n < e) ? "inside" : "outside"}' "$FIX3/edited-body.md")" "bump inside the list"

echo "upstream-check.sh: all fixtures passed"
