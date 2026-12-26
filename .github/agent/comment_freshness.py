"""Decide whether a follow-up agent turn is still needed.

Exit codes:
  0 (skip):    no outstanding work on the PR:
               - every bot review comment (top-level AND thread replies)
                 has a later session-user reply in its thread,
               - no check run on the head commit is failing,
               - no submitted review by someone else is newer than the
                 last session-user activity (reply, comment or push).
               A queued duplicate run must not start another session.
  3 (proceed): any outstanding work exists, or there are no bot comments.
  1 (error):   the GitHub API could not be queried even after retries.
               The caller must fail CLOSED, not proceed into a paid
               agent session.

The skip decision deliberately covers ALL work types: review, comment
and check_run events share one pending slot per branch, so a run that
skipped only because bot comments are answered could drop a displaced
CI failure or review.

Reads the REST API and follows pagination via the Link header.
Pass GITHUB_TOKEN in the environment for authenticated requests
(5000/h instead of the shared 60/h unauthenticated limit).
"""

import json
import os
import sys
import time
import urllib.error
import urllib.request

REPO = "DemianosHB/neodysk"
SESSION_USER = "DemianosHB"
ATTEMPTS = 3
RETRY_WAIT_SECONDS = 15
MAX_PAGES = 20  # 20 pages x 100 items is far beyond any real PR
TIMEOUT_SECONDS = 30
MAX_RATE_LIMIT_WAIT_SECONDS = 60  # honour reset hints, never sleep hours
FAILING_CONCLUSIONS = (
    "failure",
    "timed_out",
    "cancelled",
    "startup_failure",
    "action_required",
)
TOKEN = os.environ.get("GITHUB_TOKEN") or None


def request_headers() -> dict:
    headers = {"Accept": "application/vnd.github+json"}
    if TOKEN:
        headers["Authorization"] = f"Bearer {TOKEN}"
        headers["X-GitHub-Api-Version"] = "2022-11-28"
    return headers


def next_link(link_header: str) -> str | None:
    for part in link_header.split(","):
        bits = [b.strip() for b in part.split(";")]
        if len(bits) > 1 and bits[1] == 'rel="next"':
            return bits[0].strip("<>")
    return None


def fetch_once(url: str) -> tuple:
    req = urllib.request.Request(url, headers=request_headers())
    with urllib.request.urlopen(req, timeout=TIMEOUT_SECONDS) as resp:
        return json.load(resp), resp.headers.get("Link", "")


def retry_wait(exc: urllib.error.HTTPError) -> int:
    """Longer backoff when GitHub reports an exhausted rate limit."""
    if exc.code not in (403, 429):
        return RETRY_WAIT_SECONDS
    remaining = exc.headers.get("X-RateLimit-Remaining")
    reset = exc.headers.get("X-RateLimit-Reset")
    print(f"rate limit response: remaining={remaining} reset={reset}", file=sys.stderr)
    if remaining == "0" and reset and reset.isdigit():
        return max(
            RETRY_WAIT_SECONDS,
            min(int(reset) - int(time.time()), MAX_RATE_LIMIT_WAIT_SECONDS),
        )
    return RETRY_WAIT_SECONDS


def fetch_with_retries(url: str) -> tuple:
    last_error = None
    for attempt in range(1, ATTEMPTS + 1):
        try:
            return fetch_once(url)
        except urllib.error.HTTPError as exc:
            last_error = exc
            wait = retry_wait(exc)
            print(f"fetch attempt {attempt}/{ATTEMPTS} failed: HTTP {exc.code}", file=sys.stderr)
            if attempt < ATTEMPTS:
                time.sleep(wait)
        except (urllib.error.URLError, json.JSONDecodeError, RuntimeError, OSError) as exc:
            last_error = exc
            print(f"fetch attempt {attempt}/{ATTEMPTS} failed: {exc}", file=sys.stderr)
            if attempt < ATTEMPTS:
                time.sleep(RETRY_WAIT_SECONDS)
    raise last_error


def fetch_paginated(url: str) -> list:
    """Fetch every page of a list endpoint (wrapped collections included)."""
    items = []
    for _ in range(MAX_PAGES):
        data, link = fetch_with_retries(url)
        if isinstance(data, dict):
            for key in ("check_runs", "reviews", "comments"):
                if key in data:
                    data = data[key]
                    break
        items.extend(data)
        url = next_link(link)
        if not url:
            return items
    raise RuntimeError(f"pagination exceeded {MAX_PAGES} pages; refusing to guess")


def thread_root(comment: dict) -> int:
    """Thread root id of a comment (replies point at their root)."""
    return comment.get("in_reply_to_id") or comment["id"]


def main() -> int:
    pr = sys.argv[1]
    base = f"https://api.github.com/repos/{REPO}"
    try:
        pr_info, _ = fetch_with_retries(f"{base}/pulls/{pr}")
        head_sha = pr_info["head"]["sha"]
        comments = fetch_paginated(f"{base}/pulls/{pr}/comments?per_page=100")
        reviews = fetch_paginated(f"{base}/pulls/{pr}/reviews?per_page=100")
        issue_comments = fetch_paginated(f"{base}/issues/{pr}/comments?per_page=100")
        check_runs = fetch_paginated(f"{base}/commits/{head_sha}/check-runs?per_page=100")
        head_commit, _ = fetch_with_retries(f"{base}/commits/{head_sha}")
    except Exception as exc:
        print(f"freshness check failed: {exc}", file=sys.stderr)
        return 1

    # 1) Bot review comments (top-level and replies) need a later
    #    session-user reply in the SAME thread.
    bot = [c for c in comments if str(c["user"]["login"]).endswith("[bot]")]
    if not bot:
        print("No bot comments; proceeding.")
        return 3

    def answered(c: dict) -> bool:
        return any(
            thread_root(r) == thread_root(c)
            and r["user"]["login"] == SESSION_USER
            and r["created_at"] > c["created_at"]
            for r in comments
        )

    unanswered = [c["id"] for c in bot if not answered(c)]
    if unanswered:
        print(f"{len(unanswered)} unanswered bot comment(s), incl. thread replies; proceeding.")
        return 3

    # 2) Failing checks on the head commit are outstanding work, even when
    #    the run that reported them was displaced by a comment run.
    failing = [
        c["name"]
        for c in check_runs
        if c.get("status") == "completed" and c.get("conclusion") in FAILING_CONCLUSIONS
    ]
    if failing:
        print(f"failing check(s) on head {head_sha[:7]}: {failing}; proceeding.")
        return 3

    # 3) A submitted review by someone else is outstanding until the
    #    session user reacted anywhere on the PR (thread reply, issue
    #    comment, own review) or pushed a newer head commit.
    activity = [
        c["created_at"]
        for c in comments + issue_comments
        if c["user"]["login"] == SESSION_USER
    ]
    activity += [
        r["submitted_at"]
        for r in reviews
        if r["user"]["login"] == SESSION_USER and r.get("submitted_at")
    ]
    head_date = (
        head_commit.get("commit", {}).get("committer", {}).get("date") or ""
    )
    activity.append(head_date)
    last_activity = max(activity)
    outstanding_reviews = [
        r["id"]
        for r in reviews
        if r["user"]["login"] != SESSION_USER
        and r.get("state") != "PENDING"
        and r.get("submitted_at")
        and r["submitted_at"] > last_activity
    ]
    if outstanding_reviews:
        print(
            f"{len(outstanding_reviews)} review(s) without later session-user "
            "activity; proceeding."
        )
        return 3

    print("No outstanding work (comments, checks, reviews); skipping the agent turn.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
