#!/usr/bin/env bash
# upstream-check.sh -- scan upstream infinidysk/infinidysk for new feat/fix commits
# and file one issue per applicable commit in this fork.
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
#   5. Every remaining candidate becomes one issue labeled `upstream`, titled
#      `[rust] upstream: <subject>`, in the same format as the manually filed
#      candidates (#109-#135): PR link, commit SHA, subject, affected fork files,
#      the bulk tracking issue, the `git apply` path-rewrite recipe and a
#      done-when checklist. When issues were filed, a comment listing them is
#      added to the open bulk tracking issue ("cherry-pick candidates").
#
# State lives entirely in the filed issues (their bodies carry the SHAs), so a
# re-run never duplicates: the base is derived from them again.
#
# Usage: upstream-check.sh [--repo owner/repo] [--upstream owner/repo] [--branch main]
#          [--label upstream] [--types "feat fix perf"] [--dep-scopes "deps"]
#          [--substantive-net 500] [--max-issues 10] [--lookback-days 14] [--dry-run]
# Environment: GH_TOKEN (required, used by gh), DRY_RUN=true (same as --dry-run),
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
# Scopes that mark a `chore`/`build` commit as a dependency bump worth an issue.
dep_scopes="deps"
# Net added code lines that make a commit of an otherwise ignored type substantive.
substantive_net=500
# Extensions counted as code, and generated files that must not count (a lockfile
# bump would otherwise look like a feature).
code_extensions=".rs .ts .tsx .js .jsx .sql .py .cs .toml .sh"
generated_suffixes="Cargo.lock package-lock.json pnpm-lock.yaml yarn.lock .snap"
max_issues=10
lookback_days=14
max_list="${UPSTREAM_CHECK_MAX_LIST:-500}"
dry_run="false"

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

# All upstream SHAs (full 40-hex and backticked short form) referenced by
# label-carrying issues: one per line, lowercase.
fetch_tracked_shas() {
  gh issue list --repo "$repo" --state all --label "$label" --limit 250 \
    --json number,title,body --jq '.[] | (.title + "\n" + .body)' > "$tmp/issues-text.txt"
  { grep -oE '\b[0-9a-f]{40}\b' "$tmp/issues-text.txt" || true; } | sort -u > "$tmp/tracked-full.txt"
  { grep -oE '`[0-9a-f]{8,12}`' "$tmp/issues-text.txt" | tr -d '`' || true; } | sort -u > "$tmp/tracked-short.txt"
  cat "$tmp/tracked-full.txt" "$tmp/tracked-short.txt" | sort -u > "$tmp/tracked.txt"
}

# Upstream branch commits, newest first: sha<TAB>committer-date<TAB>subject.
# A failed page (e.g. a transient rate limit) just ends the listing; the next
# run picks up what was missed because the base only advances via filed issues.
fetch_upstream_commits() {
  local page=1 json total=0
  : > "$tmp/commits.tsv"
  while (( page <= max_list / 100 + 1 )); do
    if ! json="$(gh api "repos/$upstream/commits?sha=$branch&per_page=100&page=$page" \
      --jq '.[] | [.sha, .commit.committer.date, (.commit.message | split("\n")[0])] | @tsv')"; then
      log "warning: fetching $upstream@$branch commits page $page failed; continuing with the pages fetched so far"
      break
    fi
    [[ -z "$json" ]] && break
    printf '%s\n' "$json" >> "$tmp/commits.tsv"
    total="$(wc -l < "$tmp/commits.tsv")"
    (( total >= max_list )) && break
    ((page++))
  done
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

# True (0) when this fork's git history already references the upstream PR or SHA
# (port commits cite "upstream #1234" or the upstream SHA in their message).
# `--max-count=1` instead of `| head -n 1`: under `pipefail` the SIGPIPE that head
# causes turns a *matching* git log into a failed pipeline, so a ported commit
# looked unported and was filed again.
already_ported() {
  local sha="$1" pr="$2" short
  short="${sha:0:10}"
  if [[ -n "$pr" ]]; then
    git log --format='%s' --max-count=1 -i --grep="#$pr" --grep="$short" 2>/dev/null | grep -q . && return 0
  else
    git log --format='%s' --max-count=1 --grep="$short" 2>/dev/null | grep -q . && return 0
  fi
  return 1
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

# Open bulk tracking issue ("cherry-pick candidates"), or empty.
find_bulk_issue() {
  gh issue list --repo "$repo" --state open --label "$label" --limit 50 \
    --json number,title \
    --jq '[.[] | select((.title | ascii_downcase) | contains("cherry-pick"))] | (.[0].number // empty)'
}

ensure_label() {
  if ! gh label list --repo "$repo" --json name --jq '.[].name' | grep -qx "$label"; then
    if [[ "$dry_run" == "true" ]]; then
      log "DRY-RUN: label '$label' missing, would create it"
    else
      gh label create "$label" --repo "$repo" --color 5319e7 \
        --description "Cherry-pick candidates / tracking of upstream $upstream $branch"
    fi
  fi
}

type_allowed() {
  local t="$1" allowed
  for allowed in $types; do
    [[ "$t" == "$allowed" ]] && return 0
  done
  return 1
}

# True (0) when a commit of an otherwise ignored type is a dependency bump: a
# `chore`/`build` commit whose scope is one of --dep-scopes or a variant of it
# (`deps`, `deps-dev`, ...). Upstream files dependency bumps as `fix(deps)` and
# `chore(deps)` alike, so the type filter alone loses half of them.
is_dep_bump() {
  local t="$1" scope="$2" allowed
  [[ "$t" == "chore" || "$t" == "build" ]] || return 1
  for allowed in $dep_scopes; do
    if [[ "$scope" == "$allowed" || "$scope" == "$allowed-"* ]]; then
      return 0
    fi
  done
  return 1
}

# Per-file additions/deletions of one upstream commit, cached in $tmp as
# filename<TAB>additions<TAB>deletions. Returns non-zero when the API call fails.
commit_files() {
  local sha="$1" cache="$tmp/files-$1.tsv"
  if [[ ! -s "$cache" ]]; then
    if ! gh api "repos/$upstream/commits/$sha" \
      --jq '.files[] | [.filename, (.additions // 0), (.deletions // 0)] | @tsv' > "$cache"; then
      rm -f "$cache"
      return 1
    fi
  fi
  return 0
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

issue_body() {
  # $1 = output file; rest via globals: pr_link, sha, short, day, subject,
  # files_line, bulk, note
  local out="$1"
  {
    printf '%s\n' "Cherry-pick candidate from upstream [$upstream](https://github.com/$upstream) \`$branch\`." ""
    printf '%s\n' "- Upstream PR: $pr_link"
    printf '%s\n' "- Upstream commit: \`$sha\` (\`$short\`, $day)"
    printf '%s\n' "- Subject: $subject"
    printf '%s\n' "- Files affected in this fork (under \`rust/\`): $files_line"
    [[ -n "$bulk" ]] && printf '%s\n' "- Bulk tracking issue: #$bulk"
    printf '%s\n' "" "$note" "" "## How to port" "" \
      "This fork keeps the workspace under \`rust/\`, so apply the upstream patch with a path rewrite:" "" \
      '```bash' \
      "git diff $sha^ $sha | sed -e 's|^a/|a/rust/|' -e 's|^b/|b/rust/|' | git apply -3" \
      '```' "" \
      "Conflicts are expected — the \`rust\` branch has its own commits touching the same files." "" \
      "## Done when" "" \
      "- [ ] Checked against the \`rust\` branch — not already ported" \
      "- [ ] Patch ported to the \`rust\` branch (manually adjusted where needed)" \
      "- [ ] Build and affected tests pass" \
      "- [ ] PR references this issue (\`Closes #<number>\`)"
  } > "$out"
}

main() {
  local base="" base_date="" window_start="" sha date subject pr short type scope
  local candidates=0 created=0 skipped_ported=0 skipped_na=0 skipped_ignored=0 overflow=0
  local rechecked=0 substantial=0
  local created_refs=""

  ensure_label
  fetch_tracked_shas
  fetch_upstream_commits

  if [[ -s "$tmp/commits.tsv" ]]; then
    if base="$(choose_base)"; then
      base="${base%%$'\t'*}"
      base_date="$(grep -F "$base" "$tmp/commits.tsv" | head -n 1 | cut -f2)"
      log "base: already tracked upstream commit $base ($base_date)"
    elif base="$(porting_base)"; then
      base="${base%%$'\t'*}"
      base_date="$(grep -F "$base" "$tmp/commits.tsv" | head -n 1 | cut -f2)"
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
  else
    log "no upstream commits visible on $upstream@$branch; nothing to do"
    summary "upstream-check: no upstream commits visible on $upstream@$branch"
    return 0
  fi

  bulk="$(find_bulk_issue || true)"

  # Candidates: inside the re-check window, allowed type (or a dependency bump, or
  # substantive despite an ignored type), not a merge commit, not already ported and
  # not referenced by a tracked issue. Oldest first. The window reaches back below
  # the base on purpose -- a commit that was skipped for its type, or that a run
  # dropped past --max-issues, is re-offered here instead of being lost the moment a
  # newer commit moves the base past it.
  : > "$tmp/candidates.tsv"
  while IFS=$'\t' read -r sha date subject; do
    if [[ -n "$window_start" && "$date" < "$window_start" ]]; then continue; fi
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
    if [[ -z "$type" ]] || { ! type_allowed "$type" && ! is_dep_bump "$type" "$scope"; }; then
      if [[ -z "$type" ]] || ! is_substantive "$sha"; then
        skipped_ignored=$((skipped_ignored + 1))
        continue
      fi
      substantial=$((substantial + 1))
      log "substantive (ignored type $type, $(net_code_lines "$sha") net code lines): $short $subject"
    fi
    printf '%s\t%s\t%s\n' "$sha" "$date" "$subject" >> "$tmp/candidates.tsv"
  done < "$tmp/commits.tsv"
  tac "$tmp/candidates.tsv" > "$tmp/candidates-oldest-first.tsv" || true

  while IFS=$'\t' read -r sha date subject; do
    candidates=$((candidates + 1))
    if [[ -n "$base_date" && "$date" < "$base_date" ]]; then
      rechecked=$((rechecked + 1))
    fi
    if (( candidates > max_issues )); then
      overflow=$((overflow + 1))
      continue
    fi
    pr="$(pr_number_of "$subject")"
    short="${sha:0:10}"
    if [[ -n "$pr" ]]; then
      pr_link="<https://github.com/$upstream/pull/$pr>"
    else
      pr_link="none (pushed directly to $branch)"
    fi

    if ! commit_files "$sha"; then
      log "warning: fetching files of $short failed; leaving it for the next run"
      continue
    fi
    cut -f1 "$tmp/files-$sha.tsv" | map_files > "$tmp/mapped.tsv"

    local counterparts areas misses files_line note day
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

    title="[rust] upstream: $subject"
    issue_body "$tmp/body.md"
    created=$((created + 1))
    if [[ "$dry_run" == "true" ]]; then
      log "DRY-RUN: would create issue: $title"
      created_refs="${created_refs}- [ ] $title ($short)\n"
    else
      local num url
      # gh issue create has no --json flag; it prints the new issue's URL on stdout.
      url="$(gh issue create --repo "$repo" --title "$title" --body-file "$tmp/body.md" \
        --label "$label")"
      num="${url##*/}"
      log "created issue #$num: $title"
      created_refs="${created_refs}- [ ] $title ([#$num]($url))\n"
    fi
  done < "$tmp/candidates-oldest-first.tsv"

  if [[ "$dry_run" != "true" && "$created" -gt 0 && -n "$bulk" ]]; then
    {
      printf 'upstream-check run %s: %d new candidate(s) filed above.\n' \
        "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$created"
      printf '%b' "$created_refs"
    } > "$tmp/comment.md"
    gh issue comment "$bulk" --repo "$repo" --body-file "$tmp/comment.md"
    log "commented on bulk tracking issue #$bulk"
  fi

  local dry_note=""
  if [[ "$dry_run" == "true" ]]; then
    dry_note=" (DRY-RUN, nothing created)"
  fi

  summary "## Upstream check ($upstream@$branch)" \
    "- candidates (allowed type, inside the re-check window): $candidates" \
    "- re-checked below the base (--lookback-days $lookback_days): $rechecked" \
    "- issues filed: $created$dry_note" \
    "- skipped, already ported in this fork: $skipped_ported" \
    "- skipped, no fork counterpart: $skipped_na" \
    "- substantive commits behind an ignored type (>= $substantive_net net code lines): $substantial" \
    "- ignored (other commit types): $skipped_ignored" \
    "- beyond --max-issues $max_issues: $overflow"
  if [[ -n "$created_refs" ]]; then
    summary "### Filed" "$created_refs"
  fi
  log "done: $candidates candidate(s), $created issue(s)$dry_note, $rechecked re-checked below base, $substantial substantive, $skipped_ported already ported, $skipped_na not applicable, $overflow beyond cap"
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


