import asyncio
import os

from mistralai import agents


def build_prompt() -> tuple[str, str]:
    task = os.environ.get("AGENT_TASK", "issue")

    if task == "issue":
        number = os.environ["ISSUE_NUMBER"]
        title = os.environ["ISSUE_TITLE"]
        body = os.environ.get("ISSUE_BODY") or "(no issue body)"
        url = os.environ["ISSUE_URL"]
        prompt = (
            f"Work on GitHub issue #{number}: {title}\n"
            f"Issue URL: {url}\n\n"
            f"Issue body:\n{body}\n\n"
            "Follow your instructions exactly: clone the repo, read AGENTS.md and "
            "rust/AGENTS.md first, implement, run cargo fmt (your ONLY cargo "
            "command - never build, clippy or test in-session), then open a "
            "pull request against `rust`, comment the PR link on issue "
            f"#{number}, and END your turn. Do not monitor or wait for CI; a "
            "separate automation starts a new turn for check failures and "
            "review comments. If branch `agent/issue-{number}` or a pull "
            "request for it already exists, continue that work instead of "
            "starting over."
        )
        return task, prompt

    if task == "review":
        number = os.environ["PR_NUMBER"]
        url = os.environ["PR_URL"]
        prompt = (
            f"Review feedback arrived on your pull request #{number} ({url}). "
            "Read the review and EVERY review comment on this PR, including "
            "bot comments (PR-Agent, zizmor, CodeQL): `gh pr view {number} "
            "--json reviews` and `gh api repos/DemianosHB/Neodysk/pulls/{number}/comments`. "
            "Address each actionable comment per your rules - security findings "
            "(zizmor, CodeQL) are mandatory to fix. Commit your changes, rebase "
            "from a clean tree, push to the same branch once, and reply briefly "
            "to comments you disagree with. Do NOT wait for CI; a separate "
            "automation handles check failures. Comments already addressed by "
            "your existing commits need only a short reply, not another push. "
            "If nothing is actionable, say so and stop."
        )
        return task, prompt

    if task == "ci":
        branch = os.environ["BRANCH"]
        prompt = (
            f"A CI check failed on your branch `{branch}`. First find its pull "
            f"request (`gh pr list --head {branch} --json number,url`) and check "
            "the CURRENT state (`gh pr checks <pr>`): if the failure was already "
            "fixed by a newer commit or everything is green now, say so and stop. "
            "Otherwise read the failed job's log tail, fix the failure from the "
            "log alone (never run cargo build/clippy/test in-session), commit, "
            "rebase from a clean tree, and push ONCE. Do NOT wait for CI; a "
            "separate automation handles further check failures. Be idempotent: "
            "never push the same fix twice."
        )
        return task, prompt

    raise SystemExit(f"unknown AGENT_TASK: {task}")


async def main() -> None:
    task, prompt = build_prompt()
    agent = agents.Agent.load_from(agent_name="neodysk-issue-agent")
    # Blocking ON PURPOSE: the job (and its per-issue/PR concurrency
    # group) stays open until the turn finishes, so a second trigger for
    # the same issue or PR queues instead of racing the running session.
    # The session itself is durable: if this job dies, the turn keeps
    # running on Mistral.
    result = await agent.run(prompt)
    text = getattr(result, "text", "") or ""
    print(f"[{task}] turn finished.")
    if text:
        print(text[:2000])


if __name__ == "__main__":
    asyncio.run(main())
