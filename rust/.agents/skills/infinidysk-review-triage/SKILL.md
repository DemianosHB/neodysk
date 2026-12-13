---
name: infinidysk-review-triage
description: How to address PR-Agent reviews and GitHub Code Quality / code scanning findings on an infinidysk PR, including replying, resolving threads and checking review state. Use when asked to address review comments, bot findings or PR feedback.
---

# Addressing reviews and scanning findings

## PR-Agent

PR-Agent (`.github/workflows/pr-agent.yml`) posts its review and code suggestions as PR comments from `github-actions[bot]`.

1. Reply to every finding with what you fixed (with the commit) or why you skipped or declined it.
2. Resolve every review thread it opened, including skipped or declined ones.
3. To get a fresh review after your fixes, comment `/review` (and `/improve` for new suggestions); a new push also triggers one. Only maintainers and collaborators can trigger it.
4. Check the PR review state. Never dismiss a review just to bypass protection; report a blocker for an authorized maintainer.

## Code Quality and code scanning

In the same pass:

1. Wait for the current commit's quality and security analyses to finish.
2. List open alerts: `gh api --paginate "repos/<owner>/<repo>/code-scanning/alerts?ref=refs/pull/<n>/merge&state=open"`, and read the PR's review threads from the GitHub bots. Use `--jq` to keep only the fields you need.
3. Fix each finding, or dismiss it with a stated reason when it is a false positive or will not be fixed. Resolve its PR thread, when present.
4. After pushing fixes, wait for that commit's analyses and repeat. If analysis cannot finish, report the pass as incomplete.
