# Shared by stamp-release-notes.sh and user-release-notes.sh: which merged PRs carry a
# plain-language note, and its text.

# The text of a PR body's "Release note (plain language)" section on one line, or null.
def plain_note:
  (.body // "") as $b |
  ($b | split("\n")) as $l |
  ([range(0; ($l | length)) | select($l[.] | test("^#{1,6}[ \t]+.*[Rr]elease[ -]?[Nn]ote"))] | first) as $h |
  if $h == null then null
  else
    ([range($h + 1; ($l | length)) | select($l[.] | test("^#{1,6}[ \t]"))] | first // ($l | length)) as $e |
    ($l[$h + 1 : $e] | join("\n") | gsub("^\\s+|\\s+$"; "") | gsub("\\s+"; " "))
  end;

# One "* <note> ([#N](url))" bullet per PR of the input array that has a note, oldest merge
# first. PRs labeled `release-notes: skip` and empty or "N/A" notes are left out.
def highlights:
  [ .[]
    | . as $p
    | select(((.labels // []) | map(.name) | index("release-notes: skip")) == null)
    | plain_note as $note
    | select($note != null and (($note | test("(?i)^[-–— ]*(n/?a|none|tbd|-)([ ]*([–—():.,].*)?)?[ ]*$")) | not))
    | {note: $note, number: $p.number, url: $p.url, mergedAt: $p.mergedAt}
  ] | sort_by(.mergedAt) | map("* \(.note) ([#\(.number)](\(.url)))");
