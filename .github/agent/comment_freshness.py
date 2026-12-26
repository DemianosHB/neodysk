"""Decide whether a follow-up agent turn is still needed.

Exit 0 (skip): every top-level bot review comment on the PR already has a
reply from the session user, so a queued duplicate run must not start
another agent session.
Exit 1 (proceed): at least one top-level bot comment is unanswered, or
there are no bot comments at all.

Reads the public REST API without a token (public repository).
"""

import json
import sys
import urllib.request

REPO = "DemianosHB/neodysk"
SESSION_USER = "DemianosHB"


def main() -> int:
    pr = sys.argv[1]
    url = f"https://api.github.com/repos/{REPO}/pulls/{pr}/comments?per_page=100"
    req = urllib.request.Request(url, headers={"Accept": "application/vnd.github+json"})
    with urllib.request.urlopen(req) as resp:
        comments = json.load(resp)

    top = [
        c
        for c in comments
        if not c.get("in_reply_to_id") and str(c["user"]["login"]).endswith("[bot]")
    ]
    if not top:
        print("No top-level bot comments; proceeding.")
        return 1

    def answered(c: dict) -> bool:
        return any(
            r.get("in_reply_to_id") == c["id"]
            and r["user"]["login"] == SESSION_USER
            and r["created_at"] >= c["created_at"]
            for r in comments
        )

    unanswered = [c["id"] for c in top if not answered(c)]
    if unanswered:
        print(f"{len(unanswered)} unanswered bot comment(s); proceeding.")
        return 1
    print("Every bot comment already has a reply; skipping the agent turn.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
