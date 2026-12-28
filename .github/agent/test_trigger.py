import contextlib
import importlib.util
import io
from pathlib import Path
import re
import sys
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
    pass


fake_agents = types.SimpleNamespace(
    Running=Running,
    Completed=Completed,
    Blocked=Blocked,
    Failed=Failed,
    Interrupted=Interrupted,
    UnknownOutcome=UnknownOutcome,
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
        self.result_calls = []
        self.turn_ids = []
        self.cancel_calls = 0

    async def run(self, prompt):
        self.prompts.append(prompt)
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
    def __init__(self, session):
        self.session = session
        self.start_calls = 0

    async def start_session(self):
        self.start_calls += 1
        return self.session


class BuildPromptTest(unittest.TestCase):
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
                    "PR_NUMBER": "456",
                    "PR_URL": "https://example.invalid/pull/456",
                    "BRANCH": "agent/issue-123",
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


class RunAgentTurnTest(unittest.IsolatedAsyncioTestCase):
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
        self.assertIn("turn 2 of 3", session.prompts[1])
        self.assertIn("THIS session and sandbox", session.prompts[1])
        self.assertEqual(session.result_calls, [running])
        self.assertEqual(session.turn_ids, ["turn-1"])
        self.assertEqual(session.cancel_calls, 1)
        self.assertIn("continuing in the same session with turn 2/3", log)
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
            ("busy", Busy(), "unsupported turn state: Busy"),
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


if __name__ == "__main__":
    unittest.main()
