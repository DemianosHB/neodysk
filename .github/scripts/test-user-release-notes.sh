#!/usr/bin/env bash

set -euo pipefail

export TZ=UTC

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
SCRIPT="$ROOT/.github/scripts/user-release-notes.sh"
REPO="DemianosHB/neodysk"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

# A scratch clone with three Rust-line tags (v2.0.0, v2.1.0, v3.0.0) plus old-line tags
# (v0.10.0, v1.7.2-Demianos11, v1-archive) that must stay out of the intervals; the
# annotated tag dates drive the interval of --tag, including across the v2 -> v3 major
# boundary.
gitdir="$TMP/repo"
mkdir "$gitdir"
cd "$gitdir"
git init -q
git config user.email test@example.com
git config user.name Test
git config commit.gpgsign false
git config tag.gpgsign false
git commit -q --allow-empty -m init
# v1-archive is dated inside the v2.0.0..v2.1.0 window: wrongly including the old-line
# tags would shrink the v2.1.0 interval and drop #12/#54 from the expected output.
GIT_COMMITTER_DATE="2026-11-10T12:00:00+00:00" git tag -a -m old1 v0.10.0
GIT_COMMITTER_DATE="2026-11-19T12:00:00+00:00" git tag -a -m old2 v1.7.2-Demianos11
GIT_COMMITTER_DATE="2026-11-26T12:00:00+00:00" git tag -a -m old3 v1-archive
GIT_COMMITTER_DATE="2026-11-20T12:00:00+00:00" git commit -q --allow-empty -m c1
GIT_COMMITTER_DATE="2026-11-20T12:00:00+00:00" git tag -a -m t1 v2.0.0
GIT_COMMITTER_DATE="2026-11-27T12:00:00+00:00" git commit -q --allow-empty -m c2
GIT_COMMITTER_DATE="2026-11-27T12:00:00+00:00" git tag -a -m t2 v2.1.0
GIT_COMMITTER_DATE="2026-11-29T12:00:00+00:00" git commit -q --allow-empty -m c3
GIT_COMMITTER_DATE="2026-11-29T12:00:00+00:00" git tag -a -m t3 v3.0.0

# Bodies mimic the PR template: a "Release note (plain language)" section per PR.
# #12 and #54 qualify for v2.1.0; #55 is label-skipped, #56 says N/A, #58 says N/A with a
# trailing explanation (the v2.2.0 case), #62 to #65 are empty, N/A in other wordings
# or only the template's comment, #57 has no section, #61 qualifies for v3.0.0
# (its interval starts at v2.1.0, across the major boundary), #60 merged after the v3.0.0
# tag. mergedAt is deliberately unsorted (Z-suffixed like gh).
cat > "$TMP/prs.json" <<'EOF'
[
  {"number": 60, "title": "feat(api): merged after v3.0.0", "url": "https://github.com/DemianosHB/neodysk/pull/60", "mergedAt": "2026-11-30T00:00:00Z", "labels": [],
   "body": "## Summary\n\nx\n\n### Release note (plain language)\n\nMust not appear: merged after the tag."},
  {"number": 61, "title": "feat(api): serve v3 release notes", "url": "https://github.com/DemianosHB/neodysk/pull/61", "mergedAt": "2026-11-28T10:00:00Z", "labels": [],
   "body": "### Release note (plain language)\n\nThe release notes now cover every version tag, not just v2."},
  {"number": 55, "title": "feat(providers): tune connections", "url": "https://github.com/DemianosHB/neodysk/pull/55", "mergedAt": "2026-11-26T20:00:00Z", "labels": [{"name": "release-notes: skip"}],
   "body": "### Release note (plain language)\n\nSkipped by label."},
  {"number": 56, "title": "fix(api): retryable 503", "url": "https://github.com/DemianosHB/neodysk/pull/56", "mergedAt": "2026-11-26T10:00:00Z", "labels": [],
   "body": "### Release note (plain language)\n\nN/A"},
  {"number": 58, "title": "fix(deps): bump encoding_rs", "url": "https://github.com/DemianosHB/neodysk/pull/58", "mergedAt": "2026-11-26T11:00:00Z", "labels": [],
   "body": "### Release note (plain language)\n\nN/A \u2014 internal dependency bump, no user-visible change."},
  {"number": 62, "title": "fix(api): internal", "url": "https://github.com/DemianosHB/neodysk/pull/62", "mergedAt": "2026-11-26T12:00:00Z", "labels": [],
   "body": "### Release note (plain language)\n\n"},
  {"number": 63, "title": "fix(api): internal", "url": "https://github.com/DemianosHB/neodysk/pull/63", "mergedAt": "2026-11-26T12:00:00Z", "labels": [],
   "body": "### Release note (plain language)\n\nN/A - internal change."},
  {"number": 64, "title": "fix(api): internal", "url": "https://github.com/DemianosHB/neodysk/pull/64", "mergedAt": "2026-11-26T12:00:00Z", "labels": [],
   "body": "### Release note (plain language)\n\nN/A because this is internal."},
  {"number": 65, "title": "fix(api): internal", "url": "https://github.com/DemianosHB/neodysk/pull/65", "mergedAt": "2026-11-26T12:00:00Z", "labels": [],
   "body": "### Release note (plain language)\n\n<!-- 1–2 sentences\na reader understands. -->"},
  {"number": 57, "title": "chore(ci): pin action", "url": "https://github.com/DemianosHB/neodysk/pull/57", "mergedAt": "2026-11-26T09:00:00Z", "labels": [],
   "body": "## Summary\n\nNo release-note section at all."},
  {"number": 54, "title": "fix(api): double-click on a play link", "url": "https://github.com/DemianosHB/neodysk/pull/54", "mergedAt": "2026-11-25T13:00:00Z", "labels": [{"name": "bug"}],
   "body": "## Summary\n\nfix\n\n### Release note (plain language)\n\nClicking a play link twice now answers\nimmediately instead of re-checking everything.\n\n## Checklist\n\n- [ ] done"},
  {"number": 12, "title": "feat(ui): watchtower non-IMDb ids", "url": "https://github.com/DemianosHB/neodysk/pull/12", "mergedAt": "2026-11-21T09:00:00Z", "labels": [],
   "body": "### Release note (plain language)\n\nWatchlists with TVDb, TMDB or AniList IDs now work like IMDb ones."}
]
EOF

cat > "$TMP/expected.md" <<EOF
## Highlights in 2.1.0

* Watchlists with TVDb, TMDB or AniList IDs now work like IMDb ones. ([#12](https://github.com/$REPO/pull/12))
* Clicking a play link twice now answers immediately instead of re-checking everything. ([#54](https://github.com/$REPO/pull/54))

_The [full changelog](https://github.com/$REPO/blob/v2.1.0/rust/CHANGELOG.md) lists every merged change with technical details._
EOF

bash "$SCRIPT" --repo "$REPO" --tag v2.1.0 < "$TMP/prs.json" > "$TMP/actual.md"
diff -u "$TMP/expected.md" "$TMP/actual.md"

# --out writes the same notes to the file instead of stdout.
bash "$SCRIPT" --repo "$REPO" --tag v2.1.0 --out "$TMP/highlights.md" < "$TMP/prs.json"
diff -u "$TMP/expected.md" "$TMP/highlights.md"

# v3.0.0 crosses the major boundary: its interval starts at the previous Rust-line tag
# (v2.1.0), so only #61 qualifies — the v2.1.0 PRs and #60 (merged after v3.0.0) stay out.
cat > "$TMP/expected-v3.md" <<EOF
## Highlights in 3.0.0

* The release notes now cover every version tag, not just v2. ([#61](https://github.com/$REPO/pull/61))

_The [full changelog](https://github.com/$REPO/blob/v3.0.0/rust/CHANGELOG.md) lists every merged change with technical details._
EOF
bash "$SCRIPT" --repo "$REPO" --tag v3.0.0 < "$TMP/prs.json" > "$TMP/actual-v3.md"
diff -u "$TMP/expected-v3.md" "$TMP/actual-v3.md"

# The first tag has no prior Rust-line tag, so every earlier PR belongs to it; here none qualify,
# and the output file must be empty (not even a newline).
bash "$SCRIPT" --repo "$REPO" --tag v2.0.0 --out "$TMP/empty.md" < "$TMP/prs.json"
if [[ -s "$TMP/empty.md" ]]; then
  echo "expected empty output for v2.0.0, got:" >&2
  cat "$TMP/empty.md" >&2
  exit 1
fi

# An unknown tag is an error, not empty output.
if bash "$SCRIPT" --repo "$REPO" --tag v9.9.9 < "$TMP/prs.json" > /dev/null 2>&1; then
  echo "expected a failure for unknown tag v9.9.9" >&2
  exit 1
fi

echo "user-release-notes.sh: all fixtures passed"
