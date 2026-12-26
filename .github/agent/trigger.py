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

    if task in ("followup", "review", "ci"):
        # One combined task on purpose: the follow-up workflow serializes
        # all PR events into ONE pending slot per branch, so whichever run
        # survives must cover BOTH the current CI state and every review
        # comment. No outstanding work may depend on the event type that
        # happened to trigger this turn.
        number = (os.environ.get("PR_NUMBER") or "").strip()
        url = (os.environ.get("PR_URL") or "").strip()
        branch = os.environ.get("BRANCH") or "(the PR's head branch)"
        resolve = ""
        if not number:
            # e.g. a check_run not associated with a PR in its payload:
            # resolve the PR from the branch before doing anything else.
            resolve = (
                f"PR number/URL were not passed to this turn: FIRST resolve "
                f"the pull request with `gh pr list --head {branch} --json "
                f"number,url` and use that number and URL in every command "
                f"below. "
            )
            number = "<pr-number>"
            url = "<pr-url>"
        prompt = (
            f"Follow-up work arrived on your pull request #{number} ({url}), "
            f"branch `{branch}` - bot review comments and/or failed CI "
            f"checks. {resolve}Process ALL outstanding work in THIS one turn:\n"
            f"1) Current CI state: `gh pr list --head {branch} --json "
            f"number,url`, then `gh pr checks <pr>`. For each failing "
            f"check that a newer commit has not already fixed, read that "
            f"job's log tail and fix the failure from the log alone (never "
            f"run cargo build/clippy/test in-session). If everything is "
            f"green or already fixed, skip this step.\n"
            f"2) Read the review and EVERY review comment on this PR, "
            f"including bot comments (PR-Agent, zizmor, CodeQL): `gh pr "
            f"view {number} --json reviews` and `gh api --paginate "
            f"'repos/DemianosHB/Neodysk/pulls/{number}/comments?per_page=100'` "
            f"(the pagination flag is REQUIRED: the default page size of 30 "
            f"misses later threads). Address each actionable comment per "
            f"your rules - security findings (zizmor, CodeQL) are mandatory "
            f"to fix.\n"
            f"3) Commit your changes, rebase from a clean tree, and push to "
            f"the same branch ONCE. If nothing needed changes, do not push.\n"
            f"4) Then reply in EVERY bot comment thread you processed - "
            f"'Fixed in <short sha>' or 'already addressed in <sha>'; these "
            f"thread replies are REQUIRED, because the follow-up automation "
            f"uses them to skip duplicate agent turns. Comments you "
            f"disagree with get a brief reply with your reasons instead. "
            f"If you processed work that has no inline thread (a human "
            f"review, a CI failure), leave a short comment on the PR "
            f"summarizing what you did - the automation also uses that "
            f"activity to decide whether more work is outstanding.\n"
            f"NEVER submit a pull request review yourself (no `gh pr "
            f"review`, no review API call with an event): use inline "
            f"thread replies and normal PR issue comments only. A review "
            f"submission by you re-triggers this automation and causes a "
            f"paid turn loop.\n"
            f"Do NOT wait for CI; a separate automation starts another turn "
            f"for further failures or comments. If nothing is actionable "
            f"anywhere, say so in a PR comment and stop."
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
