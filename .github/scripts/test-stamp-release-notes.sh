#!/usr/bin/env bash

set -euo pipefail

export TZ=UTC

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
STAMP="$ROOT/.github/scripts/stamp-release-notes.sh"
REPO="DemianosHB/infinidysk"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

# A scratch clone with four Rust-line tags (three v2*, then v3.0.0) plus old-line tags
# (v0.10.0, v1.7.2-Demianos11, v1-archive) that must get no section; the annotated tag
# dates drive the intervals, including across the v2 -> v3 major boundary.
gitdir="$TMP/repo"
mkdir "$gitdir"
cd "$gitdir"
git init -q
git config user.email test@example.com
git config user.name Test
git config commit.gpgsign false
git config tag.gpgsign false
git commit -q --allow-empty -m init
# Wrongly including the old-line tags adds v0.x/v1.x sections and shifts the intervals,
# so the diff below fails.
GIT_COMMITTER_DATE="2026-11-01T12:00:00+00:00" git tag -a -m old1 v0.10.0
GIT_COMMITTER_DATE="2026-11-05T12:00:00+00:00" git tag -a -m old2 v1.7.2-Demianos11
GIT_COMMITTER_DATE="2026-11-08T12:00:00+00:00" git tag -a -m old3 v1-archive
GIT_COMMITTER_DATE="2026-11-20T10:00:00+00:00" git commit -q --allow-empty -m c1
GIT_COMMITTER_DATE="2026-11-20T12:00:00+00:00" git tag -a -m t1 v2.0.0-beta.11-Demianos1
GIT_COMMITTER_DATE="2026-11-24T10:00:00+00:00" git commit -q --allow-empty -m c2
GIT_COMMITTER_DATE="2026-11-25T12:00:00+00:00" git tag -a -m t2 v2-beta.03
GIT_COMMITTER_DATE="2026-11-26T10:00:00+00:00" git commit -q --allow-empty -m c3
GIT_COMMITTER_DATE="2026-11-27T12:00:00+00:00" git tag -a -m t3 v2-beta.04
GIT_COMMITTER_DATE="2026-11-29T10:00:00+00:00" git commit -q --allow-empty -m c4
GIT_COMMITTER_DATE="2026-11-29T12:00:00+00:00" git tag -a -m t4 v3.0.0

# Deliberately unsorted mergedAt (Z-suffixed like gh pr list); #12 predates the first tag,
# #60 postdates the newest (v3.0.0), #61 lands in the v3.0.0 interval across the major
# boundary. #55 has a plain-language note, #54 says N/A, and the chores (#12, #59) are left
# out, so the first tag has a heading and no list.
cat > "$TMP/prs.json" <<'EOF'
[
  {"number": 59, "title": "chore(docs): redesign rust-branch README", "url": "https://github.com/DemianosHB/infinidysk/pull/59", "mergedAt": "2026-11-27T09:00:00Z"},
  {"number": 47, "title": "fix(ui): let fetch set the form content-type", "url": "https://github.com/DemianosHB/infinidysk/pull/47", "mergedAt": "2026-11-24T08:00:00Z"},
  {"number": 55, "title": "feat(api): second change of beta.04", "url": "https://github.com/DemianosHB/infinidysk/pull/55", "mergedAt": "2026-11-26T20:00:00Z", "labels": [],
   "body": "## Summary\n\nx\n\n### Release note (plain language)\n\nThe second change,\nin plain words.\n\n## Checklist\n\n- [ ] done"},
  {"number": 12, "title": "chore: before the first tag", "url": "https://github.com/DemianosHB/infinidysk/pull/12", "mergedAt": "2026-11-01T00:00:00Z"},
  {"number": 60, "title": "feat(api): merged after the newest tag", "url": "https://github.com/DemianosHB/infinidysk/pull/60", "mergedAt": "2026-11-30T00:00:00Z"},
  {"number": 61, "title": "feat(api): first change of v3", "url": "https://github.com/DemianosHB/infinidysk/pull/61", "mergedAt": "2026-11-28T10:00:00Z"},
  {"number": 54, "title": "feat(api): first change of beta.04", "url": "https://github.com/DemianosHB/infinidysk/pull/54", "mergedAt": "2026-11-25T13:00:00Z", "labels": [],
   "body": "### Release note (plain language)\n\nN/A"}
]
EOF

cat > "$TMP/expected.md" <<EOF
## [3.0.0](https://github.com/$REPO/releases/tag/v3.0.0) (2026-11-29)

### Changes

* feat(api): first change of v3 ([#61](https://github.com/$REPO/pull/61))
* feat(api): merged after the newest tag ([#60](https://github.com/$REPO/pull/60))

## [2-beta.04](https://github.com/$REPO/releases/tag/v2-beta.04) (2026-11-27)

### Highlights

* The second change, in plain words. ([#55](https://github.com/$REPO/pull/55))

### Changes

* feat(api): first change of beta.04 ([#54](https://github.com/$REPO/pull/54))
* feat(api): second change of beta.04 ([#55](https://github.com/$REPO/pull/55))

## [2-beta.03](https://github.com/$REPO/releases/tag/v2-beta.03) (2026-11-25)

### Changes

* fix(ui): let fetch set the form content-type ([#47](https://github.com/$REPO/pull/47))

## [2.0.0-beta.11-Demianos1](https://github.com/$REPO/releases/tag/v2.0.0-beta.11-Demianos1) (2026-11-20)
EOF

bash "$STAMP" --repo "$REPO" < "$TMP/prs.json" > "$TMP/actual.md"
diff -u "$TMP/expected.md" "$TMP/actual.md"

# --out writes the same notes to the file instead of stdout.
bash "$STAMP" --repo "$REPO" --out "$TMP/stamped.md" < "$TMP/prs.json"
diff -u "$TMP/expected.md" "$TMP/stamped.md"

# The stamp is deterministic: a rerun produces identical output.
bash "$STAMP" --repo "$REPO" < "$TMP/prs.json" > "$TMP/actual2.md"
diff -u "$TMP/actual.md" "$TMP/actual2.md"

echo "stamp-release-notes.sh: all fixtures passed"
