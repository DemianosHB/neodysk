"""Decide whether a follow-up agent session starts, and check what it left.

  followup_gate.py gate    writes run=true|false to GITHUB_OUTPUT and, for a
                           session, the outstanding work to FOLLOWUP_STATE
  followup_gate.py verify  fails when the session left that work untouched

"Rust CI" and "PR Agent" both report every push to an agent branch, and each
of them starts the workflow when it finishes. The gate lets only the last one
through, so a session sees the complete CI result and all review comments of
a push, and each push costs at most one session. After MAX_ROUNDS sessions it
hands the pull request over to a human instead.

The rounds live in one status comment on the pull request. Any API error
raises and fails the job, which never starts a paid session by accident.
"""

from datetime import datetime, timezone
import json
import os
import re
import sys

import github_api
from github_api import OWNER

MAX_ROUNDS = 4
HANDOVER_LABEL = "needs-human"
WATCHED_WORKFLOWS = ("Rust CI", "PR Agent")  # keep in step with pr-agent-followup.yml
WORKFLOW_LOGIN = "github-actions[bot]"  # who GITHUB_TOKEN comments as
FAILING_CONCLUSIONS = ("failure", "timed_out", "startup_failure")
STATUS = re.compile(r"<!-- issue-agent-rounds: (\[.*?\]) -->")


def _is_bot(item: dict) -> bool:
    return item["user"]["login"].endswith("[bot]")


def find_pull(api, branch: str) -> dict | None:
    pulls = api.get_all(f"pulls?head={OWNER}:{branch}&state=open")
    return pulls[0] if pulls else None


def open_threads(comments: list, agent_login: str) -> list:
    """Threads whose last bot comment has no later reply of the agent."""
    threads = {}
    for item in sorted(comments, key=lambda c: c["id"]):
        root = item.get("in_reply_to_id") or item["id"]
        if _is_bot(item):
            thread = threads.setdefault(
                root,
                {
                    "id": root,
                    "comments": [],  # the unanswered ones, for the agent to read
                    "path": item.get("path"),
                    "line": item.get("line"),
                },
            )
            thread["comments"].append(item["id"])
        elif item["user"]["login"] == agent_login:
            threads.pop(root, None)
    return list(threads.values())


def failed_jobs(checks: list) -> list:
    jobs = []
    for item in checks:
        if item.get("conclusion") in FAILING_CONCLUSIONS:
            job = re.search(r"/job/(\d+)", item.get("details_url") or "")
            jobs.append({"name": item["name"], "job": job.group(1) if job else None})
    return jobs


def open_reviews(reviews: list, comments: list, agent_login: str) -> list:
    """Bot reviews with their own text, newer than the agent's last comment."""
    last = max(
        (c["created_at"] for c in comments if c["user"]["login"] == agent_login),
        default="",
    )
    return [
        r["id"]
        for r in reviews
        if _is_bot(r) and r.get("body") and (r.get("submitted_at") or "") > last
    ]


def status_body(rounds: list) -> str:
    return (
        f"Issue agent follow-up: round {len(rounds)} of {MAX_ROUNDS}.\n\n"
        f"<!-- issue-agent-rounds: {json.dumps(rounds)} -->"
    )


def read_rounds(issue_comments: list) -> tuple:
    for item in issue_comments:
        found = STATUS.search(item.get("body") or "")
        if found and item["user"]["login"] == WORKFLOW_LOGIN:
            return item["id"], json.loads(found.group(1))
    return None, []


def hand_over(api, pull: dict, work: dict) -> None:
    if any(label["name"] == HANDOVER_LABEL for label in pull["labels"]):
        return
    jobs = ", ".join(job["name"] for job in work["failed_jobs"]) or "none"
    count = len(work["threads"])
    threads = f"{count} open review thread{'' if count == 1 else 's'}"
    api.send(
        "POST",
        f"issues/{pull['number']}/comments",
        {
            "body": f"The issue agent stopped after {MAX_ROUNDS} follow-up rounds.\n\n"
            f"- Failing checks: {jobs}\n- {threads}\n\n"
            "Run the workflow **Issue Agent PR follow-up** by hand for another round."
        },
    )
    # The label goes last: it is what keeps the handover from repeating.
    api.send("POST", f"issues/{pull['number']}/labels", {"labels": [HANDOVER_LABEL]})


def decide(
    api,
    *,
    branch: str,
    event_sha: str,
    event_run: str,
    run_id: str,
    force: bool,
    agent_login: str,
) -> dict | None:
    """The work for a session, or None. Claims the round before returning."""
    pull = find_pull(api, branch)
    if pull is None:
        return print(f"No open pull request for {branch}; skipping.")
    number, sha = pull["number"], pull["head"]["sha"]
    issue_comments = api.get_all(f"issues/{number}/comments")
    status_id, rounds = read_rounds(issue_comments)
    claimed = any(entry["run"] == run_id for entry in rounds)

    if not force:
        if event_sha != sha:
            return print(f"{event_sha[:8]} is no longer the head commit; skipping.")
        running = [
            run["name"]
            for run in api.get_all(f"actions/runs?head_sha={sha}&event=pull_request")
            if run["name"] in WATCHED_WORKFLOWS
            and run["status"] != "completed"
            and str(run["id"]) != event_run
        ]
        if running:
            return print(f"{', '.join(running)} still running; it starts the round.")
        if not claimed and any(entry["sha"] == sha for entry in rounds):
            return print(f"{sha[:8]} already had its round; skipping.")

    review_comments = api.get_all(f"pulls/{number}/comments")
    work = {
        "failed_jobs": failed_jobs(api.get_all(f"commits/{sha}/check-runs")),
        "threads": open_threads(review_comments, agent_login),
        "reviews": open_reviews(
            api.get_all(f"pulls/{number}/reviews"),
            review_comments + issue_comments,
            agent_login,
        ),
    }
    if not force and not any(work.values()):
        return print("No failing checks and no open bot reviews; skipping.")
    if not force and not claimed and len(rounds) >= MAX_ROUNDS:
        hand_over(api, pull, work)
        return print(f"Round limit of {MAX_ROUNDS} reached; a human takes over.")

    if not claimed:
        rounds.append({"sha": sha, "run": run_id})
        body = {"body": status_body(rounds)}
        if status_id:
            api.send("PATCH", f"issues/comments/{status_id}", body)
        else:
            api.send("POST", f"issues/{number}/comments", body)
    print(f"Round {len(rounds)}: {json.dumps(work)}")
    return {
        "number": number,
        "url": pull["html_url"],
        "branch": branch,
        "sha": sha,
        "round": len(rounds),
        "manual": force,
        "started": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        **work,
    }


def verify(api, state: dict, *, branch: str, agent_login: str) -> bool:
    """A push starts the next round; without one, everything needs an answer."""
    pull = find_pull(api, branch)
    if pull is None or pull["head"]["sha"] != state["sha"]:
        print("The pull request moved on; its next CI run decides.")
        return True
    number = state["number"]
    handed_over = {thread["id"] for thread in state["threads"]}
    unanswered = [
        thread["id"]
        for thread in open_threads(api.get_all(f"pulls/{number}/comments"), agent_login)
        if thread["id"] in handed_over
    ]
    if unanswered:
        print(f"::error::No push and no reply in review threads {unanswered}.")
        return False
    if (state.get("failed_jobs") or state.get("reviews")) and not any(
        item["user"]["login"] == agent_login
        and item["created_at"] >= state.get("started", "")
        for item in api.get_all(f"issues/{number}/comments")
    ):
        print("::error::Failed checks or reviews are open, but the agent neither pushed nor commented.")
        return False
    print("Every handed-over item has an answer.")
    return True


def main(arguments: list) -> int:
    branch = os.environ["BRANCH"]
    agent_login = os.environ.get("AGENT_LOGIN") or OWNER
    state_path = os.environ["FOLLOWUP_STATE"]
    if arguments == ["verify"]:
        with open(state_path, encoding="utf-8") as file:
            state = json.load(file)
        return 0 if verify(github_api, state, branch=branch, agent_login=agent_login) else 1
    if arguments != ["gate"]:
        raise SystemExit("usage: followup_gate.py gate|verify")
    state = decide(
        github_api,
        branch=branch,
        event_sha=os.environ.get("EVENT_SHA", ""),
        event_run=os.environ.get("EVENT_RUN", ""),
        run_id=os.environ["GITHUB_RUN_ID"],
        force=os.environ.get("FORCE") == "true",
        agent_login=agent_login,
    )
    if state:
        with open(state_path, "w", encoding="utf-8") as file:
            json.dump(state, file)
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as file:
        file.write(f"run={'true' if state else 'false'}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
