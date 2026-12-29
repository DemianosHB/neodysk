import asyncio
import json
import os
import sys

from mistralai import agents


MAX_TURNS = 12  # turns in one budget; each re-run adds one budget
FOLLOWUP_MAX_TURNS = 6  # one round per push; followup_gate.py bounds the rounds
SESSION_KEY_VERSION = "resumable-v1"
OUTPUT_DISCIPLINE_PROMPT = (
    "OUTPUT LIMITS - keep every tool result small: never print whole files, "
    "large diffs or unfiltered command output. Use `rg -n -C 2` and narrow "
    "`sed -n 'START,ENDp'` ranges, and pipe chatty commands through "
    "`2>&1 | tail -40`. Read only the sections needed for the current step."
)


def _continuation_prompt(turn_number: int) -> str:
    return (
        "The previous turn reached a recoverable stop. This is continuation "
        f"turn {turn_number} for the same job. Continue the SAME task in "
        "THIS session and sandbox. Do not start over, clone again, "
        "or reread large files you already inspected. Check the existing "
        "working tree with short commands, finish the original task and its "
        "required GitHub updates, then END your turn. Work in small "
        "consistent slices, but do not end the turn merely because one slice "
        "is done. Keep every tool result small and do not wait for CI."
    )


def _max_turns(task: str) -> int:
    return MAX_TURNS if task == "issue" else FOLLOWUP_MAX_TURNS


def _issue_session_key(task: str) -> str | None:
    if task != "issue":
        return None
    number = os.environ.get("ISSUE_NUMBER", "").strip()
    run_id = os.environ.get("GITHUB_RUN_ID", "").strip()
    if not number or not run_id:
        return None
    return f"neodysk-issue-{number}-run-{run_id}-{SESSION_KEY_VERSION}"


def _workflow_attempt() -> int:
    raw = os.environ.get("GITHUB_RUN_ATTEMPT", "1").strip() or "1"
    attempt = int(raw)
    if attempt < 1:
        raise ValueError(f"invalid GITHUB_RUN_ATTEMPT: {raw!r}")
    return attempt


def _turn_key(session_key: str | None, budget: int, turn: int) -> str | None:
    if not session_key:
        return None
    return f"{session_key}:budget-{budget}:turn-{turn}"


def _followup_prompt(state: dict) -> str:
    """The work followup_gate.py found, as identifiers only.

    Comment texts stay out: they are untrusted, and the agent reads them
    itself under its rules for untrusted input.
    """
    number, branch = state["number"], state["branch"]
    work = []
    for job in state["failed_jobs"]:
        log = (
            f"`gh run view --job {job['job']} --log-failed 2>&1 | tail -80`"
            if job["job"]
            else f"see `gh pr checks {number}`"
        )
        work.append(f"- Failed check `{job['name']}`: {log}")
    for thread in state["threads"]:
        read = ", ".join(
            f"`gh api repos/DemianosHB/neodysk/pulls/comments/{comment} --jq .body`"
            for comment in thread["comments"]
        )
        work.append(
            f"- Review thread {thread['id']} on `{thread['path']}` line "
            f"{thread['line']}: {read}"
        )
    for review in state["reviews"]:
        work.append(
            f"- Review {review}: `gh api repos/DemianosHB/neodysk/pulls/"
            f"{number}/reviews/{review} --jq .body`"
        )
    if state["manual"]:
        work.append(
            "- A maintainer started this round by hand: also read the newest "
            "human review comments and PR comments and address the open ones."
        )
    items = "\n".join(work)
    return (
        f"Follow-up round {state['round']} on your pull request #{number} "
        f"({state['url']}), branch `{branch}`, head {state['sha'][:8]}. CI and "
        f"the bot review of this commit are finished. This is the complete "
        f"list of open work; everything else is already answered, so do not "
        f"reply to other threads again:\n{items}\n\n"
        f"1) Fix the failed checks and the review findings that are right. "
        f"Security findings (zizmor, CodeQL) are mandatory.\n"
        f"2) Run cargo fmt and the compile check of your instructions, commit, "
        f"rebase from a clean tree and push to the same branch ONCE. If "
        f"nothing needed changes, do not push.\n"
        f"3) Reply once in EVERY review thread listed above: 'Fixed in <short "
        f"sha>', or the reason why you decline. These replies are REQUIRED; "
        f"the automation uses them to tell open threads from answered ones.\n"
        f"4) For failed checks and reviews, leave ONE short comment on the PR "
        f"that says what you did or what blocks you.\n"
        f"Then END your turn. Do NOT wait for CI: your push starts the next "
        f"round when it is needed."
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
            "Follow your instructions exactly: clone the repo in a fresh "
            "session, or keep the existing history and working tree when this "
            "workflow resumes one. Read AGENTS.md and rust/AGENTS.md first, "
            "implement, run cargo fmt and the compile check of your "
            "instructions (.github/agent/sandbox-check.sh), then open a "
            "pull request against `rust`, comment the PR link on issue "
            f"#{number}, and END your turn. Do not monitor or wait for CI; a "
            "separate automation starts a new turn for check failures and "
            "review comments. If branch `agent/issue-{number}` or a pull "
            "request for it already exists, continue that work instead of "
            "starting over. Never clone over an existing working tree. Split "
            "large issues into small consistent slices "
            "and keep going until the whole issue and its required GitHub "
            "updates are done before ending a turn."
        )
        return task, f"{prompt}\n\n{OUTPUT_DISCIPLINE_PROMPT}"

    if task == "followup":
        with open(os.environ["FOLLOWUP_STATE"], encoding="utf-8") as file:
            return task, f"{_followup_prompt(json.load(file))}\n\n{OUTPUT_DISCIPLINE_PROMPT}"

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


async def _wait_running(session, task: str, state: object) -> object:
    while isinstance(state, agents.Running):
        _log_turn_state(task, state)
        state = await session.turn(state.turn_id).result(after=state)
    return state


async def _run_turn(
    session, task: str, prompt: str, idempotency_key: str | None
) -> object:
    state = await session.run(prompt, idempotency_key=idempotency_key)
    while isinstance(state, agents.Busy):
        # A hard-killed workflow can leave its durable turn running. Wait for
        # that turn, then retry OUR keyed start instead of duplicating it.
        print(
            f"[{task}] another turn is active; waiting before starting this run.",
            flush=True,
        )
        active = await state.turn.result()
        active = await _wait_running(session, task, active)
        _log_turn_state(task, active)
        active_stop = getattr(active, "stop_reason", None)
        active_retryable = isinstance(active, agents.Failed) and getattr(
            active.error, "retryable", False
        )
        if not (
            (isinstance(active, agents.Completed) and active_stop == "iteration_limit")
            or active_retryable
        ):
            return active
        state = await session.run(prompt, idempotency_key=idempotency_key)
    return await _wait_running(session, task, state)


async def run_agent_turn(
    agent,
    task: str,
    prompt: str,
    *,
    session_key: str | None = None,
    attempt: int = 1,
) -> None:
    if attempt < 1:
        raise ValueError(f"invalid workflow attempt: {attempt}")
    start_options = {"idempotency_key": session_key} if session_key else {}
    try:
        session = await agent.start_session(**start_options)
    except (
        agents.SessionTerminatedError,
        agents.SessionNotFoundError,
    ) as error:
        raise RuntimeError(
            f"[{task}] session is no longer available; "
            "start a new workflow run"
        ) from error
    preserve_session = False
    try:
        print(f"[{task}] session started: {session.id}", flush=True)
        next_prompt = prompt
        max_turns = _max_turns(task)
        # Attempt N may use N budgets. Stable keys replay earlier budgets
        # without starting their turns again, then unlock one fresh budget.
        max_budgets = attempt if session_key else 1
        completed_turns = 0
        for budget_number in range(1, max_budgets + 1):
            for turn_number in range(1, max_turns + 1):
                completed_turns += 1
                try:
                    state = await _run_turn(
                        session,
                        task,
                        next_prompt,
                        _turn_key(session_key, budget_number, turn_number),
                    )
                except (
                    agents.SessionTerminatedError,
                    agents.SessionNotFoundError,
                ) as error:
                    raise RuntimeError(
                        f"[{task}] session {session.id} is no longer available; "
                        "start a new workflow run"
                    ) from error
                except Exception:
                    # The same key on a re-run resolves an uncertain start
                    # instead of duplicating it. Follow-ups keep old cleanup.
                    preserve_session = bool(session_key)
                    raise

                _log_turn_state(task, state)
                stop_reason = getattr(state, "stop_reason", None)
                if isinstance(state, agents.Completed) and stop_reason is None:
                    print(f"[{task}] turn completed successfully.", flush=True)
                    _print_turn_text(task, state)
                    return

                _print_turn_text(task, state)
                retryable = isinstance(state, agents.Failed) and getattr(
                    state.error, "retryable", False
                )
                recoverable = (
                    isinstance(state, agents.Completed)
                    and stop_reason == "iteration_limit"
                ) or (bool(session_key) and retryable)
                if recoverable:
                    has_next_turn = turn_number < max_turns
                    has_next_budget = budget_number < max_budgets
                    if has_next_turn or has_next_budget:
                        if has_next_turn:
                            next_budget = budget_number
                            next_turn = turn_number + 1
                        else:
                            next_budget = budget_number + 1
                            next_turn = 1
                        reason = (
                            "iteration limit reached"
                            if isinstance(state, agents.Completed)
                            else "retryable failure returned"
                        )
                        print(
                            f"[{task}] {reason}; continuing in the same session "
                            f"with turn {next_turn}/{max_turns} in budget "
                            f"{next_budget}/{max_budgets}.",
                            flush=True,
                        )
                        next_prompt = _continuation_prompt(completed_turns + 1)
                        if not has_next_turn:
                            break
                        continue
                    preserve_session = bool(session_key)

                if isinstance(state, agents.Completed):
                    after = (
                        f" after {completed_turns} turns"
                        if stop_reason == "iteration_limit"
                        else ""
                    )
                    suffix = (
                        "; session left open for resume"
                        if preserve_session
                        else ""
                    )
                    raise RuntimeError(
                        f"[{task}] turn completed early{after}: "
                        f"stop_reason={stop_reason!r}{suffix}"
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
                    suffix = (
                        "; session left open for resume"
                        if preserve_session
                        else ""
                    )
                    raise RuntimeError(
                        f"[{task}] turn failed: {code} "
                        f"(retryable={retryable}): {message}{suffix}"
                    )
                if isinstance(state, agents.Interrupted):
                    raise RuntimeError(
                        f"[{task}] turn interrupted: {state.cause}"
                    )
                if isinstance(state, agents.UnknownOutcome):
                    raise RuntimeError(
                        f"[{task}] unknown turn outcome: {state.outcome}"
                    )
                raise RuntimeError(
                    f"[{task}] unsupported turn state: {type(state).__name__}"
                )
    finally:
        pending = sys.exc_info()[1]
        if preserve_session:
            print(
                f"[{task}] session {session.id} left open; re-run this GitHub "
                "workflow to resume the same session and sandbox.",
                flush=True,
            )
        else:
            try:
                await session.cancel()
            except Exception as cleanup_error:
                message = (
                    f"[{task}] session {session.id} cleanup failed: {cleanup_error}"
                )
                print(message, flush=True)
                if pending is None:
                    raise
                pending.add_note(message)
            else:
                print(f"[{task}] session {session.id} closed.", flush=True)


async def main() -> None:
    task, prompt = build_prompt()
    agent = agents.Agent.load_from(agent_name="neodysk-issue-agent")
    session_key = _issue_session_key(task)
    attempt = _workflow_attempt() if session_key else 1
    # Blocking ON PURPOSE: the job (and its per-issue/PR concurrency group)
    # stays open until the turns reach a terminal state, so a second trigger
    # queues instead of racing the session. An issue session key is stable
    # within one GitHub run: "Re-run failed jobs" resumes the same durable
    # session and sandbox, while a new label event starts a new run and
    # session. Stable turn keys replay earlier budgets without duplicating
    # turns; the attempt number unlocks one fresh budget per re-run.
    # Recoverable issue exhaustion leaves the session open; success and
    # non-retryable terminal states still cancel it. A hard job kill leaves
    # the durable session running, and Busy handling waits for that turn.
    await run_agent_turn(
        agent,
        task,
        prompt,
        session_key=session_key,
        attempt=attempt,
    )


if __name__ == "__main__":
    asyncio.run(main())
