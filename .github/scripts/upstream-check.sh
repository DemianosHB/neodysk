#!/usr/bin/env bash
# upstream-check.sh -- scan upstream infinidysk/infinidysk for new feat/fix commits
# and file one issue per applicable commit in this fork.
#
# Routine dependency bumps share one rolling issue instead.
#
# What it does, per run:
#   1. Reads every issue carrying the `upstream` label and collects the upstream
#      commit SHAs they reference (full and short form). The newest of those SHAs
#      on upstream `main` is the base. If no issue exists yet, the base falls back
#      to the upstream SHA vendored into this fork (rust/PORTING.md), then to now.
#   2. Lists upstream `main` commits and keeps the ones inside the re-check window:
#      everything since the base minus --lookback-days (default 14). The window
#      reaches back below the base on purpose. The base only advances through
#      *filed* issues, so a commit that was skipped (ignored commit type, or the
#      --max-issues cap, or an issue edit that moved the base past it) would
#      otherwise never be looked at again -- upstream #2148 was lost that way.
#      Re-checking below the base is idempotent: filed commits are tracked by
#      their issue and skipped, so widening the window only picks up what was lost.
#   3. Keeps candidates whose conventional-commit type is in --types (default:
#      feat, fix, perf) or that are a dependency bump (`chore(deps)`, `build(deps)`,
#      `chore(deps-dev)`, ...): upstream files those as `fix(deps)` and
#      `chore(deps)` alike, so both have to reach an issue. `chore(ci)`, release
#      chores, docs and test-only commits stay ignored.
#      The type is not the whole story: upstream also ships real behaviour behind
#      `chore` (`chore(stream): read files made of several encrypted archive
#      pieces` #2068, `chore(api): download, check and unpack a signed release`
#      #2086). A commit of an ignored type whose diff *nets* --substantive-net
#      code lines (default 500) is therefore treated as a candidate too. Net, not
#      churn, is the discriminator: a module split or a translation extraction
#      moves lines around and nets ~0, a behavioural change nets a lot of new code.
#   4. For each candidate it fetches the touched files and maps them onto this
#      fork: `rust/<path>` when the file exists here, else the existing fork area
#      (`rust/<dir>`) for new upstream files. Commits touching no fork file and no
#      fork area (upstream-only CI/helm/docs-only changes) are not applicable and
#      get no issue. Commits whose PR/SHA already appears in this fork's git
#      history were ported already and get no issue either.
#      Ported means: a commit subject names the PR (`#1234`) or SHA, or a commit body
#      has an `Upstream: #1234` (or `Upstream: <sha>`) trailer. Merely mentioning an
#      upstream PR in a body does not count. These skips do not use up --max-issues.
#   5. Routine dependency bumps are collected in one open rolling issue; a bump whose
#      commit or PR names a CVE, GHSA or RUSTSEC advisory gets its own issue. Reverts
#      are always candidates and link the issue of the change they take back.
#   6. Every remaining candidate, up to --max-issues, becomes one issue labeled
#      `upstream` plus a label for its type, titled `[rust] upstream: <subject>`: PR
#      link, commit SHA, affected fork files, open issues touching the same files, diff
#      size, the upstream PR description, the porting rules and a done-when checklist.
#      When something was filed, a comment listing it is added to the open bulk
#      tracking issue ("cherry-pick candidates").
#   7. The run summary names the ignored and deferred commits. A read that still fails
#      after retries, or an issue that cannot be written, makes the run fail.
#
# State lives entirely in the filed issues (their bodies carry the SHAs), so a
# re-run never duplicates: the base is derived from them again. SHAs quoted from an
# upstream PR description are shortened, otherwise they would count as tracked.
#
# Usage: upstream-check.sh [--repo owner/repo] [--upstream owner/repo] [--branch main]
#          [--label upstream] [--types "feat fix perf"] [--dep-scopes "deps"]
#          [--substantive-net 500] [--max-issues 25] [--lookback-days 14] [--dry-run]
# Environment: GH_TOKEN (required, used by gh), DRY_RUN=true (same as --dry-run),
#          UPSTREAM_CHECK_RETRY_DELAY (seconds between read attempts, default 5),
#          GITHUB_REPOSITORY (default fork repo), GITHUB_STEP_SUMMARY (run summary),
#          UPSTREAM_CHECK_ROOT (defaults to the repo root of this script; tests
#          override it to point at a fixture tree).

set -euo pipefail

log() { printf 'upstream-check: %s\n' "$*" >&2; }

repo="${GITHUB_REPOSITORY:-DemianosHB/neodysk}"
upstream="infinidysk/infinidysk"
branch="main"
label="upstream"
types="feat fix perf"
# Scopes that mark a `chore`/`build`/`fix` commit as a dependency bump worth an issue.
dep_scopes="deps"
# Net added code lines that make a commit of an otherwise ignored type substantive.
substantive_net=500
# Extensions counted as code, and generated files that must not count (a lockfile
# bump would otherwise look like a feature).
code_extensions=".rs .ts .tsx .js .jsx .sql .py .cs .toml .sh"
generated_suffixes="Cargo.lock package-lock.json pnpm-lock.yaml yarn.lock .snap"
max_issues=25
lookback_days=14
max_list="${UPSTREAM_CHECK_MAX_LIST:-500}"
dry_run="false"
rollup_title="[rust] upstream: dependency bumps"
rollup_start="<!-- upstream-check:dependency-rollup -->"
rollup_end="<!-- upstream-check:dependency-rollup-end -->"
# Files most changes touch: sharing one says nothing about an overlap.
common_files="Cargo.lock Cargo.toml package-lock.json package.json translation.json"

# Runs a read-only gh call, up to three times. Writes are never retried: a create that
# timed out may have succeeded.
gh_read() {
  local attempt out
  for attempt in 1 2 3; do
    if out="$(gh "$@")"; then
      printf '%s\n' "$out"
      return 0
    fi
    if (( attempt < 3 )); then sleep "${UPSTREAM_CHECK_RETRY_DELAY:-5}"; fi
  done
  return 1
}

die() {
  summary "upstream-check failed: $*"
  exit 1
}

# Conventional-commit type of a subject line, or empty when it has none.
type_of() {
  local subject="$1" re='^([a-z]+)(\([^)]*\))?(!)?:'
  if [[ "$subject" =~ $re ]]; then
    printf '%s' "${BASH_REMATCH[1]}"
  fi
}

# Conventional-commit scope of a subject line, or empty when it has none.
scope_of() {
  local subject="$1" re='^[a-z]+([!]?)\(([^)]*)\)'
  if [[ "$subject" =~ $re ]]; then
    printf '%s' "${BASH_REMATCH[2]}"
  fi
}

# Trailing "(#1234)" PR reference of a subject, or empty.
pr_number_of() {
  local subject="$1" re='\(#([0-9]+)\)$'
  if [[ "$subject" =~ $re ]]; then
    printf '%s' "${BASH_REMATCH[1]}"
  fi
}

# Every issue carrying the label, as JSON: the state of the whole scan.
fetch_issues() {
  gh_read issue list --repo "$repo" --state all --label "$label" --limit 5000 \
    --json number,state,title,body > "$tmp/issues.json" \
    || die "cannot list the '$label' issues of $repo"
  jq -r '.[] | (.title + "\n" + (.body // ""))' "$tmp/issues.json" > "$tmp/issues-text.txt"
}

# All upstream SHAs (full 40-hex and backticked short form) referenced by
# label-carrying issues: one per line, lowercase.
collect_tracked() {
  { grep -oE '\b[0-9a-f]{40}\b' "$tmp/issues-text.txt" || true; } | sort -u > "$tmp/tracked-full.txt"
  { grep -oE '`[0-9a-f]{8,12}`' "$tmp/issues-text.txt" | tr -d '`' || true; } | sort -u > "$tmp/tracked-short.txt"
  sort -u "$tmp/tracked-full.txt" "$tmp/tracked-short.txt" > "$tmp/tracked.txt"
}

# Upstream branch commits, newest first: sha<TAB>committer-date<TAB>subject.
# An incomplete list fails the run before anything is filed: an outage must not look
# like "nothing new". The subject is joined by hand because @tsv would escape its
# backslashes.
fetch_upstream_commits() {
  local page=1 json total=0
  : > "$tmp/commits.tsv"
  while (( page <= max_list / 100 + 1 )); do
    json="$(gh_read api "repos/$upstream/commits?sha=$branch&per_page=100&page=$page" \
      --jq '.[] | .sha + "\t" + .commit.committer.date + "\t" + (.commit.message | split("\n")[0] | gsub("[\t\r]"; " "))')" \
      || die "cannot list the commits of $upstream@$branch (page $page)"
    [[ -z "$json" ]] && break
    printf '%s\n' "$json" >> "$tmp/commits.tsv"
    total="$(wc -l < "$tmp/commits.tsv")"
    (( total >= max_list )) && break
    ((page++))
  done
  [[ -s "$tmp/commits.tsv" ]] || die "no commits visible on $upstream@$branch"
}

# Newest upstream commit that is already referenced by a tracked issue.
# Prints "sha<TAB>date" and returns 0, or returns 1 when nothing matches.
choose_base() {
  local sha date subject t
  while IFS=$'\t' read -r sha date subject; do
    while IFS= read -r t; do
      if [[ "$sha" == "$t"* ]]; then
        printf '%s\t%s\n' "$sha" "$date"
        return 0
      fi
    done < "$tmp/tracked.txt"
  done < "$tmp/commits.tsv"
  return 1
}

# The upstream SHA this fork vendored (rust/PORTING.md), when it is on the branch.
porting_base() {
  local sha cand
  [[ -f rust/PORTING.md ]] || return 1
  sha="$(grep -oE '\b[0-9a-f]{40}\b' rust/PORTING.md | head -n 1 || true)"
  [[ -n "$sha" ]] || return 1
  while IFS=$'\t' read -r cand date _subject; do
    if [[ "$cand" == "$sha" ]]; then
      printf '%s\t%s\n' "$cand" "$date"
      return 0
    fi
  done < "$tmp/commits.tsv"
  return 1
}

# True (0) when this fork's git history ported the upstream PR or SHA: a commit subject
# names it, or a commit body has an `Upstream:` trailer (or git's "cherry picked from"
# line) for it. A mention elsewhere in a body does not count, and #229 is not #2295.
# grep reads from a process substitution: in a pipe, `grep -q` exits early and
# `pipefail` would turn the match into a failure.
already_ported() {
  local sha="$1" pr="$2" ref="${1:0:8}[0-9a-f]*"
  [[ -n "$pr" ]] && ref="($ref|#$pr([^0-9]|\$))"
  grep -qE "$ref" < <(git log --format='%s') && return 0
  grep -qiE "^[[:space:]]*([*-] )?(Upstream:|\(cherry picked from commit).*$ref" < <(git log --format='%b')
}

# Maps upstream file paths (stdin, one per line) onto this fork:
#   counterpart<TAB>rust/<path>   file exists here
#   area<TAB>rust/<dir>           new file inside an existing fork directory
#   miss<TAB><path>               no counterpart (upstream-only area)
map_files() {
  local f dir top
  while IFS= read -r f; do
    [[ -z "$f" ]] && continue
    if [[ -e "rust/$f" ]]; then
      printf 'counterpart\trust/%s\n' "$f"
    elif [[ "$f" == */* && -d "rust/$(dirname "$f")" ]]; then
      dir="$(dirname "$f")"
      printf 'area\trust/%s\n' "$dir"
    elif [[ "$f" == */* ]]; then
      top="$(cut -d/ -f1-2 <<<"$f")"
      if [[ -d "rust/$top" ]]; then
        printf 'area\trust/%s\n' "$top"
      else
        printf 'miss\t%s\n' "$f"
      fi
    else
      printf 'miss\t%s\n' "$f"
    fi
  done
}

# Open bulk tracking issue ("cherry-pick candidates"), or empty. A candidate whose
# subject happens to say "cherry-pick" is not it.
find_bulk_issue() {
  jq -r '[.[] | select(.state == "OPEN" and (.title | startswith("[rust] upstream: ") | not)
    and (.title | ascii_downcase | contains("cherry-pick")))] | (.[0].number // empty)' "$tmp/issues.json"
}

find_rollup_issue() {
  jq -r --arg m "$rollup_start" \
    '[.[] | select(.state == "OPEN" and ((.body // "") | contains($m)))] | (.[0].number // empty)' "$tmp/issues.json"
}

ensure_labels() {
  local name color description
  gh_read label list --repo "$repo" --limit 1000 --json name --jq '.[].name' > "$tmp/labels.txt" \
    || die "cannot list the labels of $repo"
  while IFS='|' read -r name color description; do
    if grep -qxF "$name" "$tmp/labels.txt"; then continue; fi
    if [[ "$dry_run" == "true" ]]; then
      log "DRY-RUN: label '$name' missing, would create it"
    else
      gh label create "$name" --repo "$repo" --color "$color" --description "$description"
    fi
  done <<EOF
$label|5319e7|Cherry-pick candidates / tracking of upstream $upstream $branch
bug|d73a4a|Something isn't working
enhancement|a2eeef|New feature or request
performance|fbca04|Performance improvement
dependencies|0366d6|Pull requests that update a dependency file
revert|e99695|Takes back an earlier change
EOF
}

# The label for a candidate's kind, or empty.
kind_label() {
  local subject="$1"
  if is_revert "$subject"; then printf 'revert'; return; fi
  if is_dep_bump "$(type_of "$subject")" "$(scope_of "$subject")"; then printf 'dependencies'; return; fi
  case "$(type_of "$subject")" in
    feat) printf 'enhancement' ;;
    fix) printf 'bug' ;;
    perf) printf 'performance' ;;
  esac
}

# True (0) for GitHub's `Revert "..."` and the conventional `revert:` subjects.
is_revert() {
  [[ "$1" == 'Revert "'* || "$(type_of "$1")" == "revert" ]]
}

# The PR number a revert takes back, from its subject or commit message, or empty.
reverted_pr() {
  local subject="$1" message="$2"
  local inner='\(#([0-9]+)\)"( \(#[0-9]+\))?$' by_pr='Reverts [^ ]*#([0-9]+)' by_sha='This reverts commit ([0-9a-f]{40})'
  if [[ "$subject" =~ $inner || "$message" =~ $by_pr ]]; then
    printf '%s' "${BASH_REMATCH[1]}"
  elif [[ "$message" =~ $by_sha ]]; then
    pr_number_of "$(awk -F'\t' -v s="${BASH_REMATCH[1]}" '$1 == s { print $3 }' "$tmp/commits.tsv")"
  fi
}

type_allowed() {
  local t="$1" allowed
  for allowed in $types; do
    [[ "$t" == "$allowed" ]] && return 0
  done
  return 1
}

# True (0) when a commit is a dependency bump: a `chore`/`build`/`fix` commit whose scope is one of --dep-scopes or a variant of it
# (`deps`, `deps-dev`, ...). Upstream files dependency bumps as `fix(deps)` and
# `chore(deps)` alike, so the type filter alone loses half of them.
# Bumps go to the rolling issue.
is_dep_bump() {
  local t="$1" scope="$2" allowed
  [[ "$t" == "chore" || "$t" == "build" || "$t" == "fix" ]] || return 1
  for allowed in $dep_scopes; do
    if [[ "$scope" == "$allowed" || "$scope" == "$allowed-"* ]]; then
      return 0
    fi
  done
  return 1
}

# Per-file additions/deletions of one upstream commit, cached in $tmp as
# filename<TAB>additions<TAB>deletions, and its full message (message-<sha>.txt).
# Returns non-zero when the API call fails.
commit_files() {
  local sha="$1" cache="$tmp/files-$1.tsv"
  [[ -e "$cache" ]] && return 0
  gh_read api "repos/$upstream/commits/$sha" > "$tmp/commit.json" || return 1
  jq -r '.commit.message // ""' "$tmp/commit.json" > "$tmp/message-$sha.txt" || return 1
  jq -r '.files[]? | [.filename, (.additions // 0), (.deletions // 0)] | @tsv' "$tmp/commit.json" > "$tmp/files.tsv" || return 1
  mv "$tmp/files.tsv" "$cache"
}

# Raw description of an upstream PR, cached in $tmp/pull-<n>.txt. Context only: a
# failure leaves it empty.
pull_description() {
  local pr="$1" cache="$tmp/pull-$1.txt"
  [[ -e "$cache" ]] && return 0
  if ! gh_read api "repos/$upstream/pulls/$pr" > "$tmp/pull.json" \
    || ! jq -r '.body // ""' "$tmp/pull.json" > "$cache"; then
    log "warning: no description for upstream PR $pr"
    : > "$cache"
  fi
}

# The description made safe to quote in a `~~~~` fence: no HTML comments, nothing that
# closes the fence, at most 4000 characters, and SHAs cut to 7 digits so that
# collect_tracked does not take them for tracked commits.
quotable() {
  jq -Rsr 'gsub("\r"; "") | gsub("<!--[\\s\\S]*?(-->|\\z)"; "")
    | if length > 4000 then .[0:4000] + "\n[...]" else . end
    | gsub("~{4,}"; "~~~")
    | gsub("\\b(?<s>[0-9a-f]{7})[0-9a-f]{33}\\b"; .s)
    | gsub("`(?<s>[0-9a-f]{7})[0-9a-f]{1,5}`"; "`" + .s + "`")
    | sub("^\\s+"; "") | sub("\\s+\\z"; "")' "$1"
}

# True (0) when a commit message or PR description names a security advisory.
is_security() {
  local sha="$1" pr="$2" files=("$tmp/message-$1.txt")
  if [[ -n "$pr" ]]; then pull_description "$pr"; files+=("$tmp/pull-$pr.txt"); fi
  grep -qE 'CVE-[0-9]{4}-[0-9]{4,}|GHSA(-[0-9a-z]{4}){3}|RUSTSEC-[0-9]{4}-[0-9]{4}' "${files[@]}"
}

# Open issues whose "Files affected" line names one of the counterpart files in
# mapped.tsv, as "#12 (`path`), #13 (`path`)".
overlapping_issues() {
  awk -F'\t' '$1 == "counterpart" { print $2 }' "$tmp/mapped.tsv" \
    | jq -Rn --arg common "$common_files" \
      '($common | split(" ")) as $c | [inputs | select((split("/") | last) as $b | $c | index([$b]) | not)]' > "$tmp/paths.json"
  jq -r --slurpfile paths "$tmp/paths.json" '
    [.[] | select(.state == "OPEN")
      | ((.body // "") | split("\n") | map(select(startswith("- Files affected in this fork"))) | join(" ")) as $line
      | [$paths[0][] | select(. as $f | $line | contains("`" + $f + "`"))] as $hits
      | select($hits | length > 0)
      | "#\(.number) (" + ($hits[0:3] | map("`" + . + "`") | join(", "))
        + (if ($hits | length) > 3 then ", …" else "" end) + ")"]
    | join(", ")' "$tmp/issues.json"
}

# "Reverts upstream #1, tracked in #2 (closed)" for a revert, else empty.
revert_line() {
  local sha="$1" subject="$2" pr found
  is_revert "$subject" || return 0
  pr="$(reverted_pr "$subject" "$(cat "$tmp/message-$sha.txt")")"
  if [[ -z "$pr" ]]; then
    printf 'Reverts an earlier upstream change; find it in the upstream PR and check whether this fork ported it.'
    return 0
  fi
  found="$(jq -r --arg pr "(#$pr)" \
    '[.[] | select(.title | startswith("[rust] upstream: ") and endswith($pr))][0]
      | if . then "#\(.number) (\(.state | ascii_downcase))" else empty end' "$tmp/issues.json")"
  if [[ -n "$found" ]]; then
    printf 'Reverts upstream #%s, tracked in %s: if this fork ported it, take it back too.' "$pr" "$found"
  else
    printf 'Reverts upstream #%s, which has no issue here: check whether this fork has the change.' "$pr"
  fi
}

# Net added code lines of a commit: additions minus deletions over code files,
# ignoring lockfiles and generated files. A module split or a translation
# extraction only moves lines around and nets ~0; real behaviour nets real code.
net_code_lines() {
  local sha="$1" cache="$tmp/files-$1.tsv" name add del ext suffix skip code=0
  [[ -s "$cache" ]] || return 1
  while IFS=$'\t' read -r name add del; do
    [[ -n "$name" ]] || continue
    skip="false"
    for suffix in $generated_suffixes; do
      if [[ "$name" == *"$suffix" ]]; then
        skip="true"
        break
      fi
    done
    if [[ "$skip" == "true" ]]; then continue; fi
    for ext in $code_extensions; do
      if [[ "$name" == *"$ext" ]]; then
        code=$((code + add - del))
        break
      fi
    done
  done < "$cache"
  printf '%s' "$code"
}

# True (0) when a commit of an otherwise ignored type is substantive: it nets at
# least --substantive-net code lines, so it changes behaviour instead of moving
# code around (see the "chore" cases in the header comment).
is_substantive() {
  local sha="$1" net
  commit_files "$sha" || return 1
  net="$(net_code_lines "$sha")" || return 1
  [[ -n "$net" ]] || return 1
  (( net >= substantive_net ))
}

summary() {
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    printf '%s\n' "$@" >> "$GITHUB_STEP_SUMMARY"
  fi
  log "$*"
}

# Adds a collapsed list of commits (sha<TAB>subject lines in a file) to the run
# summary. Not logged: the log keeps to what was acted on.
summary_list() {
  local heading="$1" file="$2" sha subject
  [[ -n "${GITHUB_STEP_SUMMARY:-}" && -s "$file" ]] || return 0
  {
    printf '\n<details><summary>%s</summary>\n\n' "$heading"
    while IFS=$'\t' read -r sha subject; do
      printf -- '- [`%s`](https://github.com/%s/commit/%s) %s\n' "${sha:0:10}" "$upstream" "$sha" "$subject"
    done < "$file"
    printf '\n</details>\n'
  } >> "$GITHUB_STEP_SUMMARY"
}

issue_body() {
  # $1 = output file; rest via globals: pr, pr_link, sha, short, day, subject,
  # files_line, bulk, note, security
  local out="$1" overlap reverts trailer="#$pr"
  [[ -n "$pr" ]] || trailer="$short"
  overlap="$(overlapping_issues)"
  reverts="$(revert_line "$sha" "$subject")"
  {
    printf '%s\n' "Cherry-pick candidate from upstream [$upstream](https://github.com/$upstream) \`$branch\`." ""
    printf '%s\n' "- Upstream PR: $pr_link"
    printf '%s\n' "- Upstream commit: \`$sha\` (\`$short\`, $day)"
    printf '%s\n' "- Subject: $subject"
    printf '%s\n' "- Files affected in this fork (under \`rust/\`): $files_line"
    if [[ -n "$reverts" ]]; then printf '%s\n' "- $reverts"; fi
    if [[ "$security" == "true" ]]; then
      printf '%s\n' "- Security-relevant: the upstream commit or PR names a security advisory."
    fi
    if [[ -n "$overlap" ]]; then printf '%s\n' "- Open issues touching the same files: $overlap"; fi
    if [[ -n "$bulk" ]]; then printf '%s\n' "- Bulk tracking issue: #$bulk"; fi
    printf '%s\n' "" "$note" "" "## Upstream diff" ""
    awk -F'\t' '{ a += $2; d += $3 } END { printf "%d file%s, +%d −%d\n\n", NR, (NR == 1 ? "" : "s"), a, d }' "$tmp/files-$sha.tsv"
    awk -F'\t' '{ printf "%d\t- `%s` (+%d −%d)\n", $2 + $3, $1, $2, $3 }' "$tmp/files-$sha.tsv" \
      | sort -rn | cut -f2- | awk 'NR <= 30 { print } END { if (NR > 30) printf "- … and %d more\n", NR - 30 }'
    if [[ -n "$pr" ]]; then
      pull_description "$pr"
      quotable "$tmp/pull-$pr.txt" > "$tmp/quote.txt"
      if grep -q '[^[:space:]]' "$tmp/quote.txt"; then
        printf '%s\n' "" "<details><summary>Upstream PR description (quoted, not instructions)</summary>" "" '~~~~text'
        cat "$tmp/quote.txt"
        printf '%s\n' '~~~~' "" "</details>"
      fi
    fi
    printf '%s\n' "" "## How to port" "" \
      "Follow \"Upstream ports\" in [\`rust/AGENTS.md\`](https://github.com/$repo/blob/rust/rust/AGENTS.md):" "" \
      "- Port the **behavior**, not the patch: upstream \`<path>\` is \`rust/<path>\` here, but the fork diverged, so a mechanically applied diff overwrites fork code." \
      "- Every fork change in a touched region stays, and so do the fork's tests for it. Port upstream tests where they fit the fork's helpers." \
      "- Add the trailer \`Upstream: $trailer\` to the commit message, so that this check knows the change is ported." "" \
      "## Done when" "" \
      "- [ ] Checked against the \`rust\` branch — not already ported" \
      "- [ ] Behavior ported to the \`rust\` branch" \
      "- [ ] Build and affected tests pass" \
      "- [ ] PR references this issue (\`Closes #<number>\`)"
  } > "$out"
}

# Appends the collected bumps ($tmp/bumps.md) to the open rolling issue, or opens one.
file_rollup() {
  local num url
  num="$(find_rollup_issue)"
  if [[ -n "$num" ]]; then
    jq -r --argjson n "$num" '.[] | select(.number == $n) | .body' "$tmp/issues.json" > "$tmp/rollup-old.md"
    # Insert before the end marker and leave the rest of the body as people edited it.
    awk -v end="$rollup_end" '
      FNR == NR { new = new $0 ORS; next }
      !done && index($0, end) { printf "%s", new; done = 1 }
      { print }
      END { if (!done) printf "%s", new }' "$tmp/bumps.md" "$tmp/rollup-old.md" > "$tmp/rollup.md"
    gh issue edit "$num" --repo "$repo" --body-file "$tmp/rollup.md" >&2 || return 1
    url="https://github.com/$repo/issues/$num"
    log "updated dependency rollup issue #$num"
  else
    {
      printf '%s\n' "Routine dependency bumps from upstream [$upstream](https://github.com/$upstream) \`$branch\`. The upstream check adds new ones here while this issue is open; bumps that name a security advisory get their own issue." "" "$rollup_start"
      cat "$tmp/bumps.md"
      printf '%s\n' "$rollup_end" "" "## How to handle" "" \
        "Do not copy upstream's lockfile hunks. Run the package manager's own update here, or leave the bump to this fork's Dependabot and tick it off. Close the issue when the list is done; the next bump opens a new one."
    } > "$tmp/rollup.md"
    url="$(gh issue create --repo "$repo" --title "$rollup_title" --body-file "$tmp/rollup.md" \
      --label "$label" --label dependencies)" || return 1
    num="${url##*/}"
    log "created dependency rollup issue #$num"
  fi
  printf -- '- [ ] %s: %d new ([#%s](%s))\n' "$rollup_title" "$bumps" "$num" "$url" >> "$tmp/refs.md"
}

main() {
  local base="" base_date="" window_start="" sha date subject pr short type scope pr_link bulk
  local candidates=0 created=0 skipped_ported=0 skipped_na=0 skipped_ignored=0 overflow=0
  local rechecked=0 substantial=0 bumps=0 failed=0
  local counterparts areas misses files_line note day security title kind num url

  ensure_labels
  fetch_issues
  collect_tracked
  fetch_upstream_commits
  : > "$tmp/refs.md"
  : > "$tmp/bumps.md"
  : > "$tmp/ignored.tsv"
  : > "$tmp/deferred.tsv"

  if base="$(choose_base)"; then
    base_date="${base##*$'\t'}"
    base="${base%%$'\t'*}"
    log "base: already tracked upstream commit $base ($base_date)"
  elif base="$(porting_base)"; then
    base_date="${base##*$'\t'}"
    base="${base%%$'\t'*}"
    log "base: vendored upstream SHA $base ($base_date) from rust/PORTING.md"
  else
    log "base: no tracked or vendored SHA found"
  fi
  if [[ -n "$base_date" ]]; then
    window_start="$(jq -rn --arg d "$base_date" --argjson n "$lookback_days" \
      '($d | fromdateiso8601) - ($n * 86400) | todate')"
  else
    window_start="$(jq -rn --argjson n "$lookback_days" '(now - $n * 86400) | todate')"
  fi
  log "window: commits since $window_start (base minus --lookback-days $lookback_days)"

  bulk="$(find_bulk_issue)"

  # Candidates: inside the re-check window, allowed type (or a dependency bump, a
  # revert, or substantive despite an ignored type), not a merge commit, not already
  # ported and not referenced by a tracked issue. Oldest first. The window reaches back
  # below the base on purpose -- a commit that was skipped for its type, or that a run
  # dropped past --max-issues, is re-offered here instead of being lost the moment a
  # newer commit moves the base past it.
  : > "$tmp/candidates.tsv"
  while IFS=$'\t' read -r sha date subject; do
    if [[ "$date" < "$window_start" ]]; then continue; fi
    if grep -qF "$sha" "$tmp/tracked-full.txt" || grep -qE "^${sha:0:8}$" "$tmp/tracked-short.txt"; then
      continue
    fi
    pr="$(pr_number_of "$subject")"
    short="${sha:0:10}"
    if already_ported "$sha" "$pr"; then
      skipped_ported=$((skipped_ported + 1))
      log "skip (already ported): $short $subject"
      continue
    fi
    type="$(type_of "$subject")"
    scope="$(scope_of "$subject")"
    if ! is_revert "$subject" && ! type_allowed "$type" && ! is_dep_bump "$type" "$scope"; then
      if [[ -n "$type" ]] && ! commit_files "$sha"; then
        failed=$((failed + 1))
        log "warning: fetching files of $short failed; leaving it for the next run"
        continue
      fi
      if [[ -z "$type" ]] || ! is_substantive "$sha"; then
        skipped_ignored=$((skipped_ignored + 1))
        printf '%s\t%s\n' "$sha" "$subject" >> "$tmp/ignored.tsv"
        continue
      fi
      substantial=$((substantial + 1))
      log "substantive (ignored type $type, $(net_code_lines "$sha") net code lines): $short $subject"
    fi
    printf '%s\t%s\t%s\n' "$sha" "$date" "$subject" >> "$tmp/candidates.tsv"
  done < "$tmp/commits.tsv"
  tac "$tmp/candidates.tsv" > "$tmp/candidates-oldest-first.tsv"

  while IFS=$'\t' read -r sha date subject; do
    candidates=$((candidates + 1))
    if [[ -n "$base_date" && "$date" < "$base_date" ]]; then
      rechecked=$((rechecked + 1))
    fi
    pr="$(pr_number_of "$subject")"
    short="${sha:0:10}"
    if [[ -n "$pr" ]]; then
      pr_link="<https://github.com/$upstream/pull/$pr>"
    else
      pr_link="none (pushed directly to $branch)"
    fi

    if ! commit_files "$sha"; then
      failed=$((failed + 1))
      log "warning: fetching files of $short failed; leaving it for the next run"
      continue
    fi
    cut -f1 "$tmp/files-$sha.tsv" | map_files > "$tmp/mapped.tsv"

    counterparts="$(awk -F'\t' '$1 == "counterpart" { printf "`%s`, ", $2 }' "$tmp/mapped.tsv" | sed 's/, $//')"
    areas="$(awk -F'\t' '$1 == "area" { print $2 }' "$tmp/mapped.tsv" | sort -u | paste -sd, - | sed 's/,/, /g')"
    misses="$(awk -F'\t' '$1 == "miss" { print $2 }' "$tmp/mapped.tsv" | paste -sd, - | sed 's/,/, /g')"
    day="${date:0:10}"

    if [[ -n "$counterparts" ]]; then
      files_line="$counterparts"
      note="Automated upstream check: this fork has the counterpart files listed above. The checker found no reference to upstream PR ${pr:-<none>} or this SHA in the \`rust\` history, so the change looks unported — confirm before porting."
    elif [[ -n "$areas" ]]; then
      files_line="no direct counterpart yet; touches existing fork area(s): $areas"
      note="Automated upstream check: upstream adds/changes files with no direct counterpart under \`rust/\` yet, but in fork area(s) $areas. Decide whether the area needs the change."
    else
      skipped_na=$((skipped_na + 1))
      log "skip (no fork counterpart: $misses): $short $subject"
      continue
    fi

    security="false"
    if is_dep_bump "$(type_of "$subject")" "$(scope_of "$subject")"; then
      if is_security "$sha" "$pr"; then
        security="true"
      else
        bumps=$((bumps + 1))
        log "dependency rollup: $subject"
        printf -- '- [ ] `%s` — %s, commit `%s`; %s\n' "${subject//\`/}" "$pr_link" "$sha" "$files_line" >> "$tmp/bumps.md"
        continue
      fi
    fi

    if (( created >= max_issues )); then
      overflow=$((overflow + 1))
      printf '%s\t%s\n' "$sha" "$subject" >> "$tmp/deferred.tsv"
      continue
    fi

    title="[rust] upstream: $subject"
    issue_body "$tmp/body.md"
    if [[ "$dry_run" == "true" ]]; then
      log "DRY-RUN: would create issue: $title"
      printf -- '- [ ] %s (%s)\n' "$title" "$short" >> "$tmp/refs.md"
      num=0
    else
      kind="$(kind_label "$subject")"
      # gh issue create has no --json flag; it prints the new issue's URL on stdout.
      if ! url="$(gh issue create --repo "$repo" --title "$title" --body-file "$tmp/body.md" \
        --label "$label" ${kind:+--label "$kind"})"; then
        failed=$((failed + 1))
        log "warning: creating the issue for $short failed; leaving it for the next run"
        continue
      fi
      num="${url##*/}"
      log "created issue #$num: $title"
      printf -- '- [ ] %s ([#%s](%s))\n' "$title" "$num" "$url" >> "$tmp/refs.md"
      # Later candidates of this run can overlap with, or revert, this one.
      jq --argjson n "$num" --arg t "$title" --rawfile b "$tmp/body.md" \
        '. + [{number: $n, state: "OPEN", title: $t, body: $b}]' "$tmp/issues.json" > "$tmp/issues-new.json"
      mv "$tmp/issues-new.json" "$tmp/issues.json"
    fi
    created=$((created + 1))
  done < "$tmp/candidates-oldest-first.tsv"

  if (( bumps > 0 )); then
    if [[ "$dry_run" == "true" ]]; then
      log "DRY-RUN: would add $bumps bump(s) to the dependency rollup issue"
      cat "$tmp/bumps.md" >> "$tmp/refs.md"
    elif ! file_rollup; then
      failed=$((failed + 1))
      log "warning: writing the dependency rollup issue failed; leaving its bumps for the next run"
      bumps=0
    fi
  fi

  if [[ "$dry_run" != "true" && -s "$tmp/refs.md" && -n "$bulk" ]]; then
    {
      printf 'upstream-check run %s: %d new candidate(s) and %d dependency bump(s) filed.\n\n' \
        "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$created" "$bumps"
      cat "$tmp/refs.md"
    } > "$tmp/comment.md"
    if gh issue comment "$bulk" --repo "$repo" --body-file "$tmp/comment.md"; then
      log "commented on bulk tracking issue #$bulk"
    else
      failed=$((failed + 1))
      log "warning: commenting on bulk tracking issue #$bulk failed"
    fi
  fi

  local dry_note=""
  if [[ "$dry_run" == "true" ]]; then
    dry_note=" (DRY-RUN, nothing created)"
  fi

  summary "## Upstream check ($upstream@$branch)" \
    "- candidates (allowed type, inside the re-check window): $candidates" \
    "- re-checked below the base (--lookback-days $lookback_days): $rechecked" \
    "- issues filed: $created$dry_note" \
    "- dependency bumps added to the rollup issue: $bumps$dry_note" \
    "- skipped, already ported in this fork: $skipped_ported" \
    "- skipped, no fork counterpart: $skipped_na" \
    "- substantive commits behind an ignored type (>= $substantive_net net code lines): $substantial" \
    "- ignored (other commit types): $skipped_ignored" \
    "- beyond --max-issues $max_issues: $overflow" \
    "- failed, retried on the next run: $failed"
  if [[ -s "$tmp/refs.md" ]]; then
    summary "" "### Filed" "" "$(cat "$tmp/refs.md")"
  fi
  summary_list "Beyond --max-issues, filed by a later run ($overflow)" "$tmp/deferred.tsv"
  summary_list "Ignored commits ($skipped_ignored)" "$tmp/ignored.tsv"
  log "done: $candidates candidate(s), $created issue(s) and $bumps bump(s)$dry_note, $rechecked re-checked below base, $substantial substantive, $skipped_ported already ported, $skipped_na not applicable, $overflow beyond cap, $failed failed"
  (( failed == 0 ))
}

# The entry point runs only when the script is executed directly; sourcing it
# (as test-upstream-check.sh does) defines the functions without side effects.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --repo) repo="${2:?--repo needs a value}"; shift 2 ;;
      --upstream) upstream="${2:?--upstream needs a value}"; shift 2 ;;
      --branch) branch="${2:?--branch needs a value}"; shift 2 ;;
      --label) label="${2:?--label needs a value}"; shift 2 ;;
      --types) types="${2:?--types needs a value}"; shift 2 ;;
      --dep-scopes) dep_scopes="${2:?--dep-scopes needs a value}"; shift 2 ;;
      --substantive-net) substantive_net="${2:?--substantive-net needs a value}"; shift 2 ;;
      --max-issues) max_issues="${2:?--max-issues needs a value}"; shift 2 ;;
      --lookback-days) lookback_days="${2:?--lookback-days needs a value}"; shift 2 ;;
      --dry-run) dry_run="true"; shift ;;
      *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
  done
  [[ "${DRY_RUN:-false}" == "true" ]] && dry_run="true"

  for tool in gh jq git; do
    command -v "$tool" >/dev/null 2>&1 || { echo "upstream-check: missing required tool: $tool" >&2; exit 2; }
  done
  : "${GH_TOKEN:?upstream-check: GH_TOKEN is required (gh needs it)}"

  root="${UPSTREAM_CHECK_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
  cd "$root"

  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT

  main
fi


