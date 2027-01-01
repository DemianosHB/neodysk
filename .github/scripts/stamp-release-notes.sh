#!/usr/bin/env bash
# stamp-release-notes.sh --repo <owner/repo> [--out <file>]
#
# Writes the cumulative release notes of every Rust-line tag in this clone, newest tag
# first, as markdown: one "## [version](release-url) (date)" section per tag for the PRs
# merged into rust during that tag's interval (previous Rust-line tag .. this tag). The
# newest tag also gets PRs merged after it was created, matching the old single-tag stamp.
#
# A section has up to two lists: "Highlights", the plain-language notes of the PRs (the same
# ones as in the GitHub release, see release-notes.jq), and "Changes", the PR titles without
# the internal chore/ci/docs/test ones. The server shows "Changes" only for a version that
# CHANGELOG.md does not have (crates/infinidysk/src/release_notes.rs).
#
# Reads the merged PRs as a JSON array on stdin, exactly as
#   gh pr list --state merged --base rust --limit 5000 --json number,title,url,body,mergedAt,labels
# prints it. Tags come from the git repository in the current directory (checkout with
# fetch-tags), so the script itself needs no network access. Only Rust-line tags count
# (major version >= 2: "v[2-9]*" or "v[1-9][0-9]*"); the v0.x/v1.x tags and v1-archive
# belong to the archived C# and upstream lines and get no section. Tag timestamps are
# read as unix epochs because jq's fromdateiso8601 only parses the Z-suffixed form gh
# emits.

set -euo pipefail

repo=""
out=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --repo) repo="${2:?--repo needs a value}"; shift 2 ;;
    --out) out="${2:?--out needs a value}"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
if [[ -z "$repo" ]]; then
  echo "usage: stamp-release-notes.sh --repo <owner/repo> [--out <file>]" >&2
  exit 2
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cat > "$tmp/prs.json"
git tag -l 'v[2-9]*' 'v[1-9][0-9]*' --sort=creatordate \
  --format='{"tag":"%(refname:short)","ts":%(creatordate:unix),"day":"%(creatordate:short)"}' \
  > "$tmp/tags.jsonl"

scripts="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
notes="$(jq -L "$scripts" -s -r -j --arg repo "$repo" '
  include "release-notes";
  def section($title): if length == 0 then "" else "### \($title)\n\n" + join("\n") + "\n\n" end;
  .[0] as $prs |
  .[1:] as $tags |
  ($tags | length) as $n |
  [ range(0; $n) as $i |
    ($tags[$i]) as $t |
    (if $i == 0 then 0 else $tags[$i - 1].ts end) as $since |
    (if $i == $n - 1 then 253402300799 else $t.ts end) as $until |
    {
      tag: $t.tag,
      version: ($t.tag | sub("^v"; "")),
      day: $t.day,
      prs: ([ $prs[]
              | select((.mergedAt | fromdateiso8601) > $since and (.mergedAt | fromdateiso8601) <= $until) ]
            | sort_by(.mergedAt))
    }
  ]
  | reverse
  | .[]
  | "## [\(.version)](https://github.com/\($repo)/releases/tag/\(.tag)) (\(.day))\n\n"
    + (.prs | highlights | section("Highlights"))
    + (.prs
       | map(select(.title | test("^(\\[maintainer\\] )?(chore|ci|docs|tests?)[(!:]") | not)
             | "* \(.title) ([#\(.number)](\(.url)))")
       | section("Changes"))
' "$tmp/prs.json" "$tmp/tags.jsonl")"

if [[ -n "$out" ]]; then
  printf '%s\n' "$notes" > "$out"
else
  printf '%s\n' "$notes"
fi
