#!/usr/bin/env bash
# user-release-notes.sh --repo <owner/repo> --tag <vX.Y.Z> [--out <file>]
#
# Writes the plain-language "Highlights" section of one published release tag as markdown:
# one bullet per PR merged into rust during the tag's interval (previous Rust-line tag .. this
# tag) whose body carries a "Release note (plain language)" section (see
# .github/PULL_REQUEST_TEMPLATE.md). PRs labeled `release-notes: skip` and PRs whose note
# is empty or starts with "N/A" (with or without a trailing explanation) are left out;
# when no PR qualifies the output is empty.
#
# Reads the merged PRs as a JSON array on stdin, exactly as
#   gh pr list --state merged --base rust --limit 1000 --json number,title,url,body,mergedAt,labels
# prints it. Tags come from the git repository in the current directory (checkout with
# fetch-tags), so the script itself needs no network access. Only Rust-line tags count
# (major version >= 2: "v[2-9]*" or "v[1-9][0-9]*"); the v0.x/v1.x tags and v1-archive
# belong to the archived C# and upstream lines and stay out of the intervals. Tag
# timestamps are read as unix epochs because jq's fromdateiso8601 only parses the
# Z-suffixed form gh emits.

set -euo pipefail

repo=""
tag=""
out=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --repo) repo="${2:?--repo needs a value}"; shift 2 ;;
    --tag) tag="${2:?--tag needs a value}"; shift 2 ;;
    --out) out="${2:?--out needs a value}"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
if [[ -z "$repo" || -z "$tag" ]]; then
  echo "usage: user-release-notes.sh --repo <owner/repo> --tag <tag> [--out <file>]" >&2
  exit 2
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cat > "$tmp/prs.json"
git tag -l 'v[2-9]*' 'v[1-9][0-9]*' --sort=creatordate \
  --format='{"tag":"%(refname:short)","ts":%(creatordate:unix),"day":"%(creatordate:short)"}' \
  > "$tmp/tags.jsonl"

notes="$(jq -s -r -j --arg repo "$repo" --arg tag "$tag" '
  .[0] as $prs |
  .[1:] as $tags |
  ([range(0; ($tags | length)) | select($tags[.].tag == $tag)] | first) as $i |
  if $i == null then error("no such Rust-line tag in this clone: \($tag)") else null end |
  ($tags[$i]) as $t |
  (if $i == 0 then 0 else $tags[$i - 1].ts end) as $since |
  def plain_note:
    (.body // "") as $b |
    ($b | split("\n")) as $l |
    ([range(0; ($l | length)) | select($l[.] | test("^#{1,6}[ \t]+.*[Rr]elease[ -]?[Nn]ote"))] | first) as $h |
    if $h == null then null
    else
      ([range($h + 1; ($l | length)) | select($l[.] | test("^#{1,6}[ \t]"))] | first // ($l | length)) as $e |
      ($l[$h + 1 : $e] | join("\n") | gsub("^\\s+|\\s+$"; "") | gsub("\\s+"; " "))
    end;
  ([ $prs[]
     | select((.mergedAt | fromdateiso8601) > $since and (.mergedAt | fromdateiso8601) <= $t.ts)
     | . as $p
     | (($p.labels // []) | map(.name)) as $names
     | select(($names | index("release-notes: skip")) == null)
     | plain_note as $note
     | select($note != null and (($note | test("(?i)^[-–— ]*(n/?a|none|tbd|-)([ ]*([–—():.,].*)?)?[ ]*$")) | not))
     | {note: $note, number: $p.number, url: $p.url, mergedAt: $p.mergedAt}
   ] | sort_by(.mergedAt)) as $entries |
  if ($entries | length) == 0 then ""
  else
    "## Highlights in \($t.tag | sub("^v"; ""))\n\n"
    + ($entries | map("* \(.note) ([#\(.number)](\(.url)))") | join("\n"))
    + "\n\n_The [full changelog](https://github.com/\($repo)/blob/\($tag)/rust/CHANGELOG.md) lists every merged change with technical details._\n"
  end
' "$tmp/prs.json" "$tmp/tags.jsonl")"

if [[ -n "$out" ]]; then
  if [[ -n "$notes" ]]; then printf '%s\n' "$notes" > "$out"; else : > "$out"; fi
else
  if [[ -n "$notes" ]]; then printf '%s\n' "$notes"; fi
fi
