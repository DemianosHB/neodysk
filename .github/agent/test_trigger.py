import contextlib
import importlib.util
import io
import json
from pathlib import Path
import re
import sys
import tempfile
import types
import unittest
from unittest import mock


class State:
    def __init__(
        self,
        *,
        session_id="session-1",
        turn_id="turn-1",
        cursor="cursor-1",
        text=None,
    ):
        self.session_id = session_id
        self.turn_id = turn_id
        self.cursor = cursor
        self.text = text


class Running(State):
    pass


class Completed(State):
    def __init__(self, *args, stop_reason=None, **kwargs):
        super().__init__(*args, **kwargs)
        self.stop_reason = stop_reason


class Blocked(State):
    def __init__(self, *args, callbacks=(), **kwargs):
        super().__init__(*args, **kwargs)
        self.callbacks = callbacks


class Failed(State):
    def __init__(self, *args, error, **kwargs):
        super().__init__(*args, **kwargs)
        self.error = error


class Interrupted(State):
    def __init__(self, *args, cause, **kwargs):
        super().__init__(*args, **kwargs)
        self.cause = cause


class UnknownOutcome(State):
    def __init__(self, *args, outcome, **kwargs):
        super().__init__(*args, **kwargs)
        self.outcome = outcome


class Busy(State):
    def __init__(self, *args, turn=None, **kwargs):
        super().__init__(*args, **kwargs)
        self.turn = turn


class SessionTerminatedError(Exception):
    pass


class SessionNotFoundError(Exception):
    pass


fake_agents = types.SimpleNamespace(
    Running=Running,
    Completed=Completed,
    Blocked=Blocked,
    Failed=Failed,
    Interrupted=Interrupted,
    UnknownOutcome=UnknownOutcome,
    Busy=Busy,
    SessionTerminatedError=SessionTerminatedError,
    SessionNotFoundError=SessionNotFoundError,
)
fake_mistralai = types.ModuleType("mistralai")
fake_mistralai.agents = fake_agents

spec = importlib.util.spec_from_file_location(
    "agent_trigger", Path(__file__).with_name("trigger.py")
)
trigger = importlib.util.module_from_spec(spec)
with mock.patch.dict(sys.modules, {"mistralai": fake_mistralai}):
    spec.loader.exec_module(trigger)


class FakeTurn:
    def __init__(self, session):
        self.session = session

    async def result(self, *, after=None):
        self.session.result_calls.append(after)
        result = self.session.results.pop(0)
        if isinstance(result, Exception):
            raise result
        return result


class FakeSession:
    def __init__(
        self,
        *,
        initial=None,
        runs=(),
        results=(),
        run_error=None,
        cancel_error=None,
    ):
        self.id = "session-1"
        self.initial = initial
        self.runs = list(runs)
        self.results = list(results)
        self.run_error = run_error
        self.cancel_error = cancel_error
        self.prompts = []
        self.run_keys = []
        self.result_calls = []
        self.turn_ids = []
        self.cancel_calls = 0

    async def run(self, prompt, *, idempotency_key=None):
        self.prompts.append(prompt)
        self.run_keys.append(idempotency_key)
        if self.run_error is not None:
            raise self.run_error
        if self.runs:
            result = self.runs.pop(0)
            if isinstance(result, Exception):
                raise result
            return result
        return self.initial

    def turn(self, turn_id):
        self.turn_ids.append(turn_id)
        return FakeTurn(self)

    async def cancel(self):
        self.cancel_calls += 1
        if self.cancel_error is not None:
            raise self.cancel_error


class FakeAgent:
    def __init__(self, session, *, start_error=None):
        self.session = session
        self.start_error = start_error
        self.start_calls = 0
        self.start_options = []

    async def start_session(self, **options):
        self.start_calls += 1
        self.start_options.append(options)
        if self.start_error is not None:
            raise self.start_error
        return self.session


class BuildPromptTest(unittest.TestCase):
    def followup_state(self, **overrides):
        state = {
            "number": 456,
            "url": "https://example.invalid/pull/456",
            "branch": "agent/issue-123",
            "sha": "0123456789abcdef",
            "round": 2,
            "manual": False,
            "failed_jobs": [{"name": "lint", "job": "77"}],
            "threads": [
                {"id": 88, "comments": [90, 91], "path": "rust/a.rs", "line": 5}
            ],
            "reviews": [99],
            **overrides,
        }
        file = tempfile.NamedTemporaryFile("w", suffix=".json", delete=False)
        self.addCleanup(Path(file.name).unlink)
        with file:
            json.dump(state, file)
        return file.name

    def followup_prompt(self, **overrides):
        environment = {
            "AGENT_TASK": "followup",
            "FOLLOWUP_STATE": self.followup_state(**overrides),
        }
        with mock.patch.dict(trigger.os.environ, environment, clear=True):
            return trigger.build_prompt()[1]

    def test_followup_prompt_names_exactly_the_open_work(self):
        prompt = self.followup_prompt()
        self.assertIn("gh run view --job 77 --log-failed", prompt)
        self.assertIn("Review thread 88 ", prompt)
        self.assertIn("pulls/comments/90 ", prompt)
        self.assertIn("pulls/comments/91 ", prompt)
        self.assertIn("pulls/456/reviews/99 ", prompt)
        self.assertIn("do not reply to other threads again", prompt)
        self.assertNotIn("started this round by hand", prompt)

    def test_manual_followup_also_reads_human_comments(self):
        prompt = self.followup_prompt(manual=True, failed_jobs=[], threads=[], reviews=[])
        self.assertIn("started this round by hand", prompt)
        self.assertNotIn("Failed check", prompt)

    def test_the_prompts_ask_for_the_compile_check(self):
        self.assertIn("compile check", self.followup_prompt())
        self.assertNotIn("never build", self.followup_prompt())

    def test_output_limits_are_in_every_prompt(self):
        cases = [
            (
                "issue",
                {
                    "AGENT_TASK": "issue",
                    "ISSUE_NUMBER": "123",
                    "ISSUE_TITLE": "Test issue",
                    "ISSUE_URL": "https://example.invalid/issues/123",
                },
            ),
            (
                "followup",
                {
                    "AGENT_TASK": "followup",
                    "FOLLOWUP_STATE": self.followup_state(),
                },
            ),
        ]

        for name, environment in cases:
            with self.subTest(name=name):
                with mock.patch.dict(
                    trigger.os.environ, environment, clear=True
                ):
                    task, prompt = trigger.build_prompt()

                self.assertEqual(task, name)
                self.assertIn("OUTPUT LIMITS", prompt)
                self.assertIn("tail -40", prompt)

    def test_issue_prompt_explains_resume_and_large_slices(self):
        environment = {
            "AGENT_TASK": "issue",
            "ISSUE_NUMBER": "123",
            "ISSUE_TITLE": "Test issue",
            "ISSUE_URL": "https://example.invalid/issues/123",
        }
        with mock.patch.dict(trigger.os.environ, environment, clear=True):
            _, prompt = trigger.build_prompt()
        self.assertIn("when this workflow resumes one", prompt)
        self.assertIn("small consistent slices", prompt)
        self.assertIn("Never clone over an existing working tree", prompt)
        self.assertIn("before ending a turn", prompt)


class SessionKeyTest(unittest.TestCase):
    def test_issue_session_key_is_stable_within_one_run(self):
        environment = {"ISSUE_NUMBER": "123", "GITHUB_RUN_ID": "12345"}
        with mock.patch.dict(trigger.os.environ, environment, clear=True):
            self.assertEqual(
                trigger._issue_session_key("issue"),
                "neodysk-issue-123-run-12345-"
                f"{trigger.SESSION_KEY_VERSION}",
            )
            self.assertIsNone(trigger._issue_session_key("followup"))
        with mock.patch.dict(
            trigger.os.environ,
            {"ISSUE_NUMBER": "123", "GITHUB_RUN_ID": "67890"},
            clear=True,
        ):
            self.assertEqual(
                trigger._issue_session_key("issue"),
                "neodysk-issue-123-run-67890-"
                f"{trigger.SESSION_KEY_VERSION}",
            )

    def test_issue_session_key_requires_issue_and_run(self):
        cases = [
            {},
            {"ISSUE_NUMBER": "123"},
            {"GITHUB_RUN_ID": "12345"},
            {"ISSUE_NUMBER": " ", "GITHUB_RUN_ID": "12345"},
            {"ISSUE_NUMBER": "123", "GITHUB_RUN_ID": " "},
        ]
        for environment in cases:
            with self.subTest(environment=environment):
                with mock.patch.dict(
                    trigger.os.environ, environment, clear=True
                ):
                    self.assertIsNone(trigger._issue_session_key("issue"))

    def test_workflow_attempt_defaults_to_one(self):
        cases = [
            ({}, 1),
            ({"GITHUB_RUN_ATTEMPT": " "}, 1),
            ({"GITHUB_RUN_ATTEMPT": "2"}, 2),
        ]
        for environment, expected in cases:
            with self.subTest(environment=environment):
                with mock.patch.dict(
                    trigger.os.environ, environment, clear=True
                ):
                    self.assertEqual(trigger._workflow_attempt(), expected)

    def test_workflow_attempt_rejects_invalid_values(self):
        for raw in ("0", "-1", "not-a-number"):
            with self.subTest(raw=raw):
                with mock.patch.dict(
                    trigger.os.environ, {"GITHUB_RUN_ATTEMPT": raw}, clear=True
                ):
                    with self.assertRaises(ValueError):
                        trigger._workflow_attempt()

    def test_turn_key_is_stable_across_attempts(self):
        self.assertIsNone(trigger._turn_key(None, 1, 1))
        self.assertEqual(
            trigger._turn_key("session", 2, 3),
            "session:budget-2:turn-3",
        )

    def test_followup_budget_stays_bounded(self):
        self.assertEqual(trigger._max_turns("issue"), trigger.MAX_TURNS)
        self.assertEqual(
            trigger._max_turns("followup"), trigger.FOLLOWUP_MAX_TURNS
        )
        self.assertEqual(trigger.FOLLOWUP_MAX_TURNS, 6)


class RunAgentTurnTest(unittest.IsolatedAsyncioTestCase):
    async def test_invalid_attempt_fails_before_session_start(self):
        agent = FakeAgent(FakeSession(initial=Completed()))

        with self.assertRaisesRegex(ValueError, "invalid workflow attempt"):
            await trigger.run_agent_turn(
                agent, "issue", "test prompt", attempt=0
            )

        self.assertEqual(agent.start_calls, 0)

    async def test_running_turns_are_awaited_until_completed(self):
        first = Running(cursor="cursor-1", text="partial")
        second = Running(cursor="cursor-2", text="still working")
        completed = Completed(cursor="cursor-3", text="finished")
        session = FakeSession(initial=first, results=[second, completed])
        agent = FakeAgent(session)
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            await trigger.run_agent_turn(agent, "issue", "test prompt")

        log = output.getvalue()
        self.assertEqual(agent.start_calls, 1)
        self.assertEqual(session.prompts, ["test prompt"])
        self.assertEqual(session.result_calls, [first, second])
        self.assertEqual(session.turn_ids, ["turn-1", "turn-1"])
        self.assertEqual(session.cancel_calls, 1)
        self.assertEqual(log.count("turn state=Running"), 2)
        self.assertEqual(log.count("turn state=Completed"), 1)
        self.assertIn("turn completed successfully", log)
        self.assertIn("finished", log)
        self.assertIn("session session-1 closed", log)

    async def test_iteration_limit_continues_same_session_until_success(self):
        running = Running(turn_id="turn-1", cursor="cursor-1")
        limited = Completed(
            turn_id="turn-1",
            cursor="cursor-2",
            stop_reason="iteration_limit",
            text="partial",
        )
        completed = Completed(
            turn_id="turn-2", cursor="cursor-3", text="finished"
        )
        session = FakeSession(runs=[running, completed], results=[limited])
        agent = FakeAgent(session)
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            await trigger.run_agent_turn(agent, "issue", "test prompt")

        log = output.getvalue()
        self.assertEqual(agent.start_calls, 1)
        self.assertEqual(len(session.prompts), 2)
        self.assertEqual(session.prompts[0], "test prompt")
        self.assertIn("continuation turn 2 for the same job", session.prompts[1])
        self.assertIn("THIS session and sandbox", session.prompts[1])
        self.assertIn("do not end the turn merely", session.prompts[1])
        self.assertEqual(session.result_calls, [running])
        self.assertEqual(session.turn_ids, ["turn-1"])
        self.assertEqual(session.cancel_calls, 1)
        self.assertIn(
            f"continuing in the same session with turn 2/{trigger.MAX_TURNS}",
            log,
        )
        self.assertIn("turn completed successfully", log)
        self.assertIn("finished", log)

    async def test_iteration_limit_stops_after_max_turns(self):
        session = FakeSession(
            runs=[
                Completed(
                    turn_id=f"turn-{number}", stop_reason="iteration_limit"
                )
                for number in range(1, trigger.MAX_TURNS + 1)
            ]
        )
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(
                RuntimeError,
                re.escape(
                    f"turn completed early after {trigger.MAX_TURNS} turns: "
                    "stop_reason='iteration_limit'"
                ),
            ):
                await trigger.run_agent_turn(
                    FakeAgent(session), "issue", "test prompt"
                )

        self.assertEqual(len(session.prompts), trigger.MAX_TURNS)
        self.assertEqual(session.cancel_calls, 1)
        self.assertNotIn(
            "turn completed successfully", output.getvalue()
        )

    async def test_continuation_exception_still_closes_session(self):
        session = FakeSession(
            runs=[
                Completed(stop_reason="iteration_limit"),
                RuntimeError("continuation failed"),
            ]
        )
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(RuntimeError, "continuation failed"):
                await trigger.run_agent_turn(
                    FakeAgent(session), "issue", "test prompt"
                )

        self.assertEqual(len(session.prompts), 2)
        self.assertEqual(session.cancel_calls, 1)
        self.assertNotIn(
            "turn completed successfully", output.getvalue()
        )

    async def test_terminal_failures_are_not_reported_as_success(self):
        cases = [
            (
                "early completed",
                Completed(stop_reason="output_limit", text="partial"),
                "turn completed early",
            ),
            (
                "blocked",
                Blocked(callbacks=(object(),)),
                "turn blocked waiting for",
            ),
            (
                "blocked without callback details",
                Blocked(),
                "unknown callback",
            ),
            (
                "failed",
                Failed(
                    error=types.SimpleNamespace(
                        code="completion_unavailable",
                        message="provider unavailable",
                        retryable=True,
                    )
                ),
                "completion_unavailable",
            ),
            (
                "interrupted",
                Interrupted(cause="idle_limit"),
                "turn interrupted: idle_limit",
            ),
            (
                "unknown outcome",
                UnknownOutcome(outcome="future_outcome"),
                "unknown turn outcome: future_outcome",
            ),
            ("unknown state", object(), "unsupported turn state: object"),
        ]

        for name, state, message in cases:
            with self.subTest(name=name):
                session = FakeSession(initial=state)
                output = io.StringIO()
                with contextlib.redirect_stdout(output):
                    with self.assertRaisesRegex(RuntimeError, re.escape(message)):
                        await trigger.run_agent_turn(
                            FakeAgent(session), "followup", "test prompt"
                        )

                self.assertEqual(session.cancel_calls, 1)
                self.assertEqual(session.prompts, ["test prompt"])
                self.assertNotIn(
                    "turn completed successfully", output.getvalue()
                )

    async def test_session_run_exception_still_closes_session(self):
        session = FakeSession(run_error=RuntimeError("start failed"))
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(RuntimeError, "start failed"):
                await trigger.run_agent_turn(
                    FakeAgent(session), "issue", "test prompt"
                )

        self.assertEqual(session.cancel_calls, 1)
        self.assertNotIn("turn completed successfully", output.getvalue())

    async def test_result_exception_still_closes_session(self):
        running = Running()
        session = FakeSession(
            initial=running, results=[RuntimeError("wait failed")]
        )
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(RuntimeError, "wait failed"):
                await trigger.run_agent_turn(
                    FakeAgent(session), "issue", "test prompt"
                )

        self.assertEqual(session.result_calls, [running])
        self.assertEqual(session.cancel_calls, 1)
        self.assertNotIn("turn completed successfully", output.getvalue())

    async def test_cleanup_error_does_not_mask_turn_error(self):
        session = FakeSession(
            initial=Interrupted(cause="idle_limit"),
            cancel_error=RuntimeError("cancel failed"),
        )
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaises(RuntimeError) as caught:
                await trigger.run_agent_turn(
                    FakeAgent(session), "issue", "test prompt"
                )

        self.assertEqual(
            str(caught.exception), "[issue] turn interrupted: idle_limit"
        )
        self.assertIn("cleanup failed: cancel failed", output.getvalue())
        self.assertTrue(
            any(
                "cleanup failed: cancel failed" in note
                for note in caught.exception.__notes__
            )
        )
        self.assertEqual(session.cancel_calls, 1)

    async def test_cleanup_error_after_completed_turn_fails_job(self):
        session = FakeSession(
            initial=Completed(text="finished"),
            cancel_error=RuntimeError("cancel failed"),
        )
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(RuntimeError, "cancel failed"):
                await trigger.run_agent_turn(
                    FakeAgent(session), "issue", "test prompt"
                )

        self.assertEqual(session.cancel_calls, 1)
        self.assertIn("turn completed successfully", output.getvalue())
        self.assertIn("cleanup failed: cancel failed", output.getvalue())
        self.assertNotIn("session session-1 closed", output.getvalue())

    async def test_keyed_success_still_closes_session(self):
        session = FakeSession(initial=Completed(text="finished"))
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            await trigger.run_agent_turn(
                FakeAgent(session),
                "issue",
                "test prompt",
                session_key="issue-run-key",
                attempt=1,
            )

        self.assertEqual(session.cancel_calls, 1)
        self.assertIn("session session-1 closed", output.getvalue())
        self.assertNotIn("left open", output.getvalue())

    async def test_keyed_iteration_limit_preserves_session_and_uses_turn_keys(self):
        session = FakeSession(
            runs=[
                Completed(stop_reason="iteration_limit"),
                Completed(stop_reason="iteration_limit"),
            ]
        )
        agent = FakeAgent(session)
        output = io.StringIO()

        with mock.patch.object(trigger, "MAX_TURNS", 2):
            with contextlib.redirect_stdout(output):
                with self.assertRaisesRegex(RuntimeError, "left open for resume"):
                    await trigger.run_agent_turn(
                        agent,
                        "issue",
                        "test prompt",
                        session_key="issue-key",
                        attempt=1,
                    )

        self.assertEqual(
            agent.start_options, [{"idempotency_key": "issue-key"}]
        )
        self.assertEqual(
            session.run_keys,
            [
                "issue-key:budget-1:turn-1",
                "issue-key:budget-1:turn-2",
            ],
        )
        self.assertEqual(session.cancel_calls, 0)
        self.assertIn("re-run this GitHub workflow", output.getvalue())
        self.assertNotIn("session session-1 closed", output.getvalue())

    async def test_rerun_replays_old_budget_then_uses_fresh_keys(self):
        limited = Completed(stop_reason="iteration_limit")
        session = FakeSession(
            runs=[limited, limited, limited, limited, limited, Completed()]
        )
        agent = FakeAgent(session)
        output = io.StringIO()

        with mock.patch.object(trigger, "MAX_TURNS", 2):
            with contextlib.redirect_stdout(output):
                with self.assertRaisesRegex(RuntimeError, "left open for resume"):
                    await trigger.run_agent_turn(
                        agent,
                        "issue",
                        "test prompt",
                        session_key="issue-key",
                        attempt=1,
                    )
                self.assertEqual(session.cancel_calls, 0)
                await trigger.run_agent_turn(
                    agent,
                    "issue",
                    "test prompt",
                    session_key="issue-key",
                    attempt=2,
                )

        self.assertEqual(
            session.run_keys,
            [
                "issue-key:budget-1:turn-1",
                "issue-key:budget-1:turn-2",
                "issue-key:budget-1:turn-1",
                "issue-key:budget-1:turn-2",
                "issue-key:budget-2:turn-1",
                "issue-key:budget-2:turn-2",
            ],
        )
        self.assertEqual(
            agent.start_options,
            [{"idempotency_key": "issue-key"}] * 2,
        )
        self.assertEqual(session.cancel_calls, 1)
        self.assertIn("budget 2/2", output.getvalue())
        self.assertIn("turn completed successfully", output.getvalue())

    async def test_rerun_uses_same_key_after_uncertain_start(self):
        session = FakeSession(
            runs=[RuntimeError("start outcome unknown"), Completed()]
        )
        agent = FakeAgent(session)
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(RuntimeError, "start outcome unknown"):
                await trigger.run_agent_turn(
                    agent,
                    "issue",
                    "test prompt",
                    session_key="issue-key",
                    attempt=1,
                )
            self.assertEqual(session.cancel_calls, 0)
            await trigger.run_agent_turn(
                agent,
                "issue",
                "test prompt",
                session_key="issue-key",
                attempt=2,
            )

        self.assertEqual(
            session.run_keys,
            ["issue-key:budget-1:turn-1"] * 2,
        )
        self.assertEqual(session.cancel_calls, 1)
        self.assertIn("turn completed successfully", output.getvalue())

    async def test_terminated_keyed_session_requires_a_new_run(self):
        session = FakeSession(runs=[SessionTerminatedError("ended")])
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(RuntimeError, "start a new workflow run"):
                await trigger.run_agent_turn(
                    FakeAgent(session),
                    "issue",
                    "test prompt",
                    session_key="issue-key",
                    attempt=2,
                )

        self.assertEqual(session.cancel_calls, 1)
        self.assertNotIn("left open", output.getvalue())

    async def test_terminated_key_at_session_start_requires_a_new_run(self):
        agent = FakeAgent(None, start_error=SessionTerminatedError("ended"))

        with self.assertRaisesRegex(RuntimeError, "start a new workflow run"):
            await trigger.run_agent_turn(
                agent,
                "issue",
                "test prompt",
                session_key="issue-key",
                attempt=2,
            )

        self.assertEqual(
            agent.start_options, [{"idempotency_key": "issue-key"}]
        )

    async def test_keyed_retryable_failure_continues_with_fresh_turn_key(self):
        session = FakeSession(
            runs=[
                Failed(
                    error=types.SimpleNamespace(
                        code="completion_unavailable",
                        message="provider unavailable",
                        retryable=True,
                    )
                ),
                Completed(text="finished"),
            ]
        )
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            await trigger.run_agent_turn(
                FakeAgent(session),
                "issue",
                "test prompt",
                session_key="issue-key",
                attempt=1,
            )

        self.assertEqual(len(session.prompts), 2)
        self.assertEqual(
            session.run_keys,
            ["issue-key:budget-1:turn-1", "issue-key:budget-1:turn-2"],
        )
        self.assertIn("continuation turn 2", session.prompts[1])
        self.assertEqual(session.cancel_calls, 1)
        self.assertIn("retryable failure returned", output.getvalue())

    async def test_keyed_retryable_failure_preserves_session_at_budget_end(self):
        session = FakeSession(
            initial=Failed(
                error=types.SimpleNamespace(
                    code="completion_unavailable",
                    message="provider unavailable",
                    retryable=True,
                )
            )
        )
        output = io.StringIO()

        with mock.patch.object(trigger, "MAX_TURNS", 1):
            with contextlib.redirect_stdout(output):
                with self.assertRaisesRegex(RuntimeError, "retryable=True"):
                    await trigger.run_agent_turn(
                        FakeAgent(session),
                        "issue",
                        "test prompt",
                        session_key="issue-key",
                        attempt=1,
                    )

        self.assertEqual(session.cancel_calls, 0)
        self.assertIn("left open", output.getvalue())

    async def test_keyed_non_retryable_failure_still_closes_session(self):
        session = FakeSession(
            initial=Failed(
                error=types.SimpleNamespace(
                    code="completion_rejected",
                    message="bad request",
                    retryable=False,
                )
            )
        )
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(RuntimeError, "retryable=False"):
                await trigger.run_agent_turn(
                    FakeAgent(session),
                    "issue",
                    "test prompt",
                    session_key="issue-key",
                    attempt=1,
                )

        self.assertEqual(session.cancel_calls, 1)
        self.assertNotIn("left open", output.getvalue())

    async def test_keyed_wait_exception_preserves_session(self):
        running = Running()
        session = FakeSession(
            initial=running, results=[RuntimeError("wait failed")]
        )
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(RuntimeError, "wait failed"):
                await trigger.run_agent_turn(
                    FakeAgent(session),
                    "issue",
                    "test prompt",
                    session_key="issue-key",
                    attempt=1,
                )

        self.assertEqual(session.cancel_calls, 0)
        self.assertIn("left open", output.getvalue())

    async def test_busy_completed_turn_is_not_duplicated(self):
        session = FakeSession()
        session.runs = [Busy(turn=FakeTurn(session))]
        session.results = [Completed(text="finished")]
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            await trigger.run_agent_turn(
                FakeAgent(session), "issue", "test prompt"
            )

        self.assertEqual(session.prompts, ["test prompt"])
        self.assertEqual(session.cancel_calls, 1)
        self.assertIn("another turn is active", output.getvalue())
        self.assertIn("turn completed successfully", output.getvalue())

    async def test_busy_iteration_limit_retries_the_keyed_start(self):
        session = FakeSession()
        session.runs = [Busy(turn=FakeTurn(session)), Completed(text="finished")]
        session.results = [Completed(stop_reason="iteration_limit")]
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            await trigger.run_agent_turn(
                FakeAgent(session),
                "issue",
                "test prompt",
                session_key="issue-key",
                attempt=1,
            )

        self.assertEqual(session.prompts, ["test prompt", "test prompt"])
        self.assertEqual(
            session.run_keys,
            ["issue-key:budget-1:turn-1"] * 2,
        )
        self.assertEqual(session.cancel_calls, 1)
        self.assertIn("turn completed successfully", output.getvalue())

    async def test_busy_retryable_failure_retries_the_start(self):
        session = FakeSession()
        session.runs = [Busy(turn=FakeTurn(session)), Completed(text="finished")]
        session.results = [
            Failed(
                error=types.SimpleNamespace(
                    code="completion_unavailable",
                    message="provider unavailable",
                    retryable=True,
                )
            )
        ]
        output = io.StringIO()

        with contextlib.redirect_stdout(output):
            await trigger.run_agent_turn(
                FakeAgent(session), "issue", "test prompt"
            )

        self.assertEqual(len(session.prompts), 2)
        self.assertEqual(session.cancel_calls, 1)
        self.assertIn("turn completed successfully", output.getvalue())

    async def test_main_passes_run_scoped_key_and_attempt(self):
        agent = FakeAgent(FakeSession(initial=Completed()))
        run_turn = mock.AsyncMock()
        environment = {
            "ISSUE_NUMBER": "123",
            "GITHUB_RUN_ID": "12345",
            "GITHUB_RUN_ATTEMPT": "2",
        }
        with (
            mock.patch.dict(trigger.os.environ, environment, clear=True),
            mock.patch.object(
                trigger, "build_prompt", return_value=("issue", "test prompt")
            ),
            mock.patch.object(trigger.agents, "Agent", create=True) as agent_type,
            mock.patch.object(trigger, "run_agent_turn", run_turn),
        ):
            agent_type.load_from.return_value = agent
            await trigger.main()

        agent_type.load_from.assert_called_once_with(
            agent_name="neodysk-issue-agent"
        )
        run_turn.assert_awaited_once_with(
            agent,
            "issue",
            "test prompt",
            session_key=(
                "neodysk-issue-123-run-12345-"
                f"{trigger.SESSION_KEY_VERSION}"
            ),
            attempt=2,
        )

    async def test_main_without_run_id_uses_an_unkeyed_session(self):
        agent = FakeAgent(FakeSession(initial=Completed()))
        run_turn = mock.AsyncMock()
        with (
            mock.patch.dict(
                trigger.os.environ, {"ISSUE_NUMBER": "123"}, clear=True
            ),
            mock.patch.object(
                trigger, "build_prompt", return_value=("issue", "test prompt")
            ),
            mock.patch.object(trigger.agents, "Agent", create=True) as agent_type,
            mock.patch.object(trigger, "run_agent_turn", run_turn),
        ):
            agent_type.load_from.return_value = agent
            await trigger.main()

        run_turn.assert_awaited_once_with(
            agent,
            "issue",
            "test prompt",
            session_key=None,
            attempt=1,
        )


if __name__ == "__main__":
    unittest.main()
