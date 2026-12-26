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
            f"Read the review and EVERY review comment on this PR, including "
            f"bot comments (PR-Agent, zizmor, CodeQL): `gh pr view {number} "
            f"--json reviews` and `gh api --paginate "
            f"'repos/DemianosHB/Neodysk/pulls/{number}/comments?per_page=100'` "
            f"(- the pagination flag is REQUIRED: the default page size of 30 "
            f"misses later threads, and the automation decides from your "
            f"thread replies whether a turn is still needed). "
            f"Address each actionable comment per your rules - security findings "
            f"(zizmor, CodeQL) are mandatory to fix. Commit your changes, rebase "
            f"from a clean tree, and push to the same branch once. Then reply in "
            f"EVERY bot comment thread you processed - 'Fixed in <short sha>' "
            f"or 'already addressed in <sha>'; these thread replies are "
            f"REQUIRED, because the follow-up automation uses them to skip "
            f"duplicate agent turns. Comments you disagree with get a brief "
            f"reply with your reasons instead. Do NOT wait for CI; a separate "
            f"automation handles check failures. Comments already addressed "
            f"by your existing commits need only that short reply, not "
            f"another push. If nothing is actionable, say so and stop."
        )
        return task, prompt

    if task == "ci":
        branch = os.environ["BRANCH"]
        prompt = (
            f"A CI check failed on your branch `{branch}`. First find its pull "
            f"request (`gh pr list --head {branch} --json number,url`) and check "
            f"the CURRENT state (`gh pr checks <pr>`): if the failure was already "
            f"fixed by a newer commit or everything is green now, say so and stop. "
            f"Otherwise read the failed job's log tail, fix the failure from the "
            f"log alone (never run cargo build/clippy/test in-session), commit, "
            f"rebase from a clean tree, and push ONCE. Do NOT wait for CI; a "
            f"separate automation handles further check failures. Be idempotent: "
            f"never push the same fix twice."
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
