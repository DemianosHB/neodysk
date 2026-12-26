"""Decide whether a follow-up agent turn is still needed.

Exit codes:
  0 (skip):    every bot review comment on the PR - top-level AND thread
               replies - already has a later session-user reply in its
               thread, so a queued duplicate run must not start another
               agent session.
  3 (proceed): at least one bot comment (top-level or reply) has no
               later session-user reply in its thread, or there are no
               bot comments at all.
  1 (error):   the GitHub API could not be queried (network, rate
               limit, malformed response) even after retries. The
               caller must fail CLOSED, not proceed into a paid
               agent session.

Reads the REST API and follows pagination via the Link header.
Pass GITHUB_TOKEN in the environment for authenticated requests
(5000/h instead of the shared 60/h unauthenticated limit); without a
token the public API is used.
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
MAX_PAGES = 20  # 20 pages x 100 comments is far beyond any real PR
TIMEOUT_SECONDS = 30  # a stalled connection must not hold the
# per-branch concurrency group until the 120-minute job timeout
MAX_RATE_LIMIT_WAIT_SECONDS = 60  # honour reset hints, but never sleep hours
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


def fetch_all_comments(pr: str) -> list:
    """Fetch every review comment, following the Link rel=next header."""
    comments = []
    url = f"https://api.github.com/repos/{REPO}/pulls/{pr}/comments?per_page=100"
    for _ in range(MAX_PAGES):
        req = urllib.request.Request(url, headers=request_headers())
        with urllib.request.urlopen(req, timeout=TIMEOUT_SECONDS) as resp:
            comments.extend(json.load(resp))
            link = resp.headers.get("Link", "")
        url = next_link(link)
        if not url:
            return comments
    raise RuntimeError(f"pagination exceeded {MAX_PAGES} pages; refusing to guess freshness")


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


def fetch_with_retries(pr: str) -> list:
    last_error = None
    for attempt in range(1, ATTEMPTS + 1):
        try:
            return fetch_all_comments(pr)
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


def thread_root(comment: dict) -> int:
    """Thread root id of a comment (replies point at their root)."""
    return comment.get("in_reply_to_id") or comment["id"]


def main() -> int:
    try:
        comments = fetch_with_retries(sys.argv[1])
    except Exception as exc:
        print(f"freshness check failed: {exc}", file=sys.stderr)
        return 1

    bot = [c for c in comments if str(c["user"]["login"]).endswith("[bot]")]
    if not bot:
        print("No bot comments; proceeding.")
        return 3

    def answered(c: dict) -> bool:
        # A bot comment is answered only when the session user has
        # replied in the SAME thread no earlier than the bot comment
        # itself. A new bot finding inside an already-answered thread
        # (a reply) therefore counts as unanswered until the session
        # user responds to it.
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
    print("Every bot comment, incl. thread replies, already has a reply; skipping the agent turn.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
