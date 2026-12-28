import asyncio
import os
import sys

from mistralai import agents


MAX_TURNS = 3
OUTPUT_DISCIPLINE_PROMPT = (
    "OUTPUT LIMITS - keep every tool result small: never print whole files, "
    "large diffs or unfiltered command output. Use `rg -n -C 2` and narrow "
    "`sed -n 'START,ENDp'` ranges, and pipe chatty commands through "
    "`2>&1 | tail -40`. Read only the sections needed for the current step."
)


def _continuation_prompt(turn_number: int) -> str:
    return (
        f"The previous turn reached its iteration limit. This is turn "
        f"{turn_number} of {MAX_TURNS} for the same job. Continue the SAME "
        "task in THIS session and sandbox. Do not start over, clone again, "
        "or reread large files you already inspected. Check the existing "
        "working tree with short commands, finish the original task and its "
        "required GitHub updates, then END your turn. Keep every tool result "
        "small and do not wait for CI."
    )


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
        return task, f"{prompt}\n\n{OUTPUT_DISCIPLINE_PROMPT}"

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
        return task, f"{prompt}\n\n{OUTPUT_DISCIPLINE_PROMPT}"

    raise SystemExit(f"unknown AGENT_TASK: {task}")


def _log_turn_state(task: str, state: object) -> None:
    print(
        f"[{task}] turn state={type(state).__name__} "
        f"session_id={getattr(state, 'session_id', '(unknown)')} "
        f"turn_id={getattr(state, 'turn_id', '(unknown)')}",
        flush=True,
    )


def _print_turn_text(task: str, state: object) -> None:
    text = getattr(state, "text", "") or ""
    if text:
        print(f"[{task}] last assistant text:\n{text[:2000]}", flush=True)


async def run_agent_turn(agent, task: str, prompt: str) -> None:
    session = await agent.start_session()
    try:
        print(f"[{task}] session started: {session.id}", flush=True)
        next_prompt = prompt
        for turn_number in range(1, MAX_TURNS + 1):
            state = await session.run(next_prompt)
            while isinstance(state, agents.Running):
                _log_turn_state(task, state)
                state = await session.turn(state.turn_id).result(after=state)

            _log_turn_state(task, state)
            stop_reason = getattr(state, "stop_reason", None)
            if isinstance(state, agents.Completed) and stop_reason is None:
                print(f"[{task}] turn completed successfully.", flush=True)
                _print_turn_text(task, state)
                return

            _print_turn_text(task, state)
            if (
                isinstance(state, agents.Completed)
                and stop_reason == "iteration_limit"
                and turn_number < MAX_TURNS
            ):
                print(
                    f"[{task}] iteration limit reached; continuing in the "
                    f"same session with turn {turn_number + 1}/{MAX_TURNS}.",
                    flush=True,
                )
                next_prompt = _continuation_prompt(turn_number + 1)
                continue

            if isinstance(state, agents.Completed):
                after = (
                    f" after {turn_number} turns"
                    if stop_reason == "iteration_limit"
                    else ""
                )
                raise RuntimeError(
                    f"[{task}] turn completed early{after}: "
                    f"stop_reason={stop_reason!r}"
                )
            if isinstance(state, agents.Blocked):
                callbacks = ", ".join(
                    type(callback).__name__ for callback in state.callbacks
                ) or "unknown callback"
                raise RuntimeError(
                    f"[{task}] turn blocked waiting for: {callbacks}"
                )
            if isinstance(state, agents.Failed):
                error = state.error
                code = getattr(error, "code", None) or "unknown"
                message = getattr(error, "message", str(error))
                retryable = getattr(error, "retryable", False)
                raise RuntimeError(
                    f"[{task}] turn failed: {code} "
                    f"(retryable={retryable}): {message}"
                )
            if isinstance(state, agents.Interrupted):
                raise RuntimeError(f"[{task}] turn interrupted: {state.cause}")
            if isinstance(state, agents.UnknownOutcome):
                raise RuntimeError(
                    f"[{task}] unknown turn outcome: {state.outcome}"
                )
            raise RuntimeError(
                f"[{task}] unsupported turn state: {type(state).__name__}"
            )
    finally:
        pending = sys.exc_info()[1]
        try:
            await session.cancel()
        except Exception as cleanup_error:
            message = f"[{task}] session {session.id} cleanup failed: {cleanup_error}"
            print(message, flush=True)
            if pending is None:
                raise
            pending.add_note(message)
        else:
            print(f"[{task}] session {session.id} closed.", flush=True)


async def main() -> None:
    task, prompt = build_prompt()
    agent = agents.Agent.load_from(agent_name="neodysk-issue-agent")
    # Blocking ON PURPOSE: the job (and its per-issue/PR concurrency
    # group) stays open until the turns reach a terminal state, so a second
    # trigger for the same issue or PR queues instead of racing the session.
    # The finally block closes the session after the final turn. If the job
    # is killed hard, the durable session can still keep running on Mistral.
    await run_agent_turn(agent, task, prompt)


if __name__ == "__main__":
    asyncio.run(main())
