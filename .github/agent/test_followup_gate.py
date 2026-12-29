import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).parent))

import followup_gate as gate  # noqa: E402

AGENT = "DemianosHB"
BOT = "neodysk-pr-agent-dba[bot]"
BRANCH = "agent/issue-7"


def comment(id, login=BOT, reply_to=None):
    return {
        "id": id,
        "user": {"login": login},
        "in_reply_to_id": reply_to,
        "path": "rust/crates/stream/src/lib.rs",
        "line": 12,
        "created_at": f"2026-12-28T10:00:{id:02d}Z",
    }


def check(name, conclusion="failure", job=99):
    return {
        "name": name,
        "status": "completed",
        "conclusion": conclusion,
        "app": {"slug": "github-actions"},
        "details_url": f"https://github.com/DemianosHB/neodysk/actions/runs/5/job/{job}",
    }


class FakeApi:
    """The part of github_api the gate uses, over in-memory state."""

    def __init__(self, *, sha="sha-1", comments=(), checks=(), runs=(), reviews=()):
        self.sha = sha
        self.comments = list(comments)
        self.checks = list(checks)
        self.runs = list(runs)
        self.reviews = list(reviews)
        self.issue_comments = []
        self.labels = []
        self.open = True

    def pull(self):
        return {
            "number": 42,
            "html_url": "https://github.com/DemianosHB/neodysk/pull/42",
            "head": {"sha": self.sha, "ref": BRANCH},
            "labels": [{"name": name} for name in self.labels],
        }

    def get_all(self, path):
        if path.startswith("pulls?"):
            return [self.pull()] if self.open else []
        if path.startswith("pulls/42/comments"):
            return self.comments
        if path.startswith("pulls/42/reviews"):
            return self.reviews
        if path.startswith("issues/42/comments"):
            return self.issue_comments
        if path.startswith(f"commits/{self.sha}/check-runs"):
            return self.checks
        if path.startswith(f"actions/runs?head_sha={self.sha}"):
            return self.runs
        raise AssertionError(f"unexpected GET {path}")

    def send(self, method, path, body):
        if (method, path) == ("POST", "issues/42/comments"):
            entry = {
                "id": 1000 + len(self.issue_comments),
                "user": {"login": gate.WORKFLOW_LOGIN},
                "body": body["body"],
                "created_at": "2026-12-28T11:00:00Z",
            }
            self.issue_comments.append(entry)
            return entry
        if method == "PATCH" and path.startswith("issues/comments/"):
            for entry in self.issue_comments:
                if entry["id"] == int(path.rsplit("/", 1)[1]):
                    entry["body"] = body["body"]
                    return entry
        if (method, path) == ("POST", "issues/42/labels"):
            self.labels += body["labels"]
            return {}
        raise AssertionError(f"unexpected {method} {path}")


def decide(api, **overrides):
    options = {
        "branch": BRANCH,
        "event_sha": "sha-1",
        "event_run": "",
        "run_id": "1",
        "force": False,
        "agent_login": AGENT,
    }
    options.update(overrides)
    with contextlib.redirect_stdout(io.StringIO()):
        return gate.decide(api, **options)


class OutstandingWorkTest(unittest.TestCase):
    def test_red_ci_alone_starts_a_round(self):
        state = decide(FakeApi(checks=[check("lint", job=7), check("ui", "success")]))
        self.assertEqual(
            state["failed_jobs"],
            [{"name": "lint", "job": "7"}],
        )
        self.assertEqual(state["threads"], [])

    def test_only_unanswered_bot_threads_are_handed_over(self):
        api = FakeApi(
            comments=[
                comment(1),
                comment(2, login=AGENT, reply_to=1),
                comment(3),
                comment(4, login=AGENT),
            ]
        )
        self.assertEqual([t["id"] for t in decide(api)["threads"]], [3])

    def test_a_later_bot_reply_reopens_the_thread_once(self):
        api = FakeApi(
            comments=[
                comment(1),
                comment(2, login=AGENT, reply_to=1),
                comment(3, reply_to=1),
                comment(4, reply_to=1),
            ]
        )
        (thread,) = decide(api)["threads"]
        self.assertEqual(thread["id"], 1)
        # The agent must read the new replies, not the answered first comment.
        self.assertEqual(thread["comments"], [3, 4])

    def test_the_agent_login_is_configurable(self):
        api = FakeApi(comments=[comment(1), comment(2, login="agent-x", reply_to=1)])
        self.assertIsNotNone(decide(api))
        self.assertIsNone(decide(api, agent_login="agent-x"))

    def test_a_bot_review_with_text_counts_until_the_agent_reacts(self):
        review = {
            "id": 5,
            "user": {"login": BOT},
            "body": "Please fix",
            "state": "COMMENTED",
            "submitted_at": "2026-12-28T10:30:00Z",
        }
        api = FakeApi(reviews=[review, {**review, "id": 6, "body": ""}])
        self.assertEqual(decide(api)["reviews"], [5])
        api.issue_comments = [
            {
                "id": 1,
                "user": {"login": AGENT},
                "body": "Done",
                "created_at": "2026-12-28T10:31:00Z",
            }
        ]
        self.assertIsNone(decide(api, run_id="2"))

    def test_nothing_outstanding_is_skipped_without_a_comment(self):
        api = FakeApi(checks=[check("lint", "success")])
        self.assertIsNone(decide(api))
        self.assertEqual(api.issue_comments, [])

    def test_closed_pull_request_is_skipped(self):
        api = FakeApi(checks=[check("lint")])
        api.open = False
        self.assertIsNone(decide(api))


class OneRoundPerPushTest(unittest.TestCase):
    def test_an_event_for_an_older_commit_is_skipped(self):
        self.assertIsNone(decide(FakeApi(checks=[check("lint")]), event_sha="old"))

    def test_the_first_workflow_to_finish_leaves_the_round_to_the_other(self):
        ci = {"id": 5, "name": "Rust CI", "status": "in_progress"}
        api = FakeApi(comments=[comment(1)], runs=[ci])
        self.assertIsNone(decide(api, event_run="6"))
        ci["status"] = "completed"
        self.assertIsNotNone(decide(api, event_run="5"))

    def test_a_stale_status_of_the_triggering_run_does_not_block(self):
        api = FakeApi(
            comments=[comment(1)],
            runs=[{"id": 5, "name": "Rust CI", "status": "in_progress"}],
        )
        self.assertIsNotNone(decide(api, event_run="5"))

    def test_other_running_workflows_do_not_block(self):
        api = FakeApi(
            comments=[comment(1)],
            runs=[{"id": 9, "name": "Site", "status": "in_progress"}],
        )
        self.assertIsNotNone(decide(api))

    def test_a_second_run_for_the_same_commit_is_skipped(self):
        api = FakeApi(checks=[check("lint")])
        self.assertIsNotNone(decide(api, run_id="1"))
        self.assertIsNone(decide(api, run_id="2"))

    def test_a_rerun_of_the_same_run_continues_without_a_new_round(self):
        api = FakeApi(checks=[check("lint")])
        decide(api, run_id="1")
        self.assertEqual(decide(api, run_id="1")["round"], 1)


class RoundLimitTest(unittest.TestCase):
    def exhausted(self):
        api = FakeApi(checks=[check("lint")], comments=[comment(1)])
        for number in range(1, gate.MAX_ROUNDS + 1):
            api.sha = f"sha-{number}"
            state = decide(api, event_sha=api.sha, run_id=str(number))
            self.assertEqual(state["round"], number)
        api.sha = "sha-last"
        return api

    def test_the_limit_is_four_and_uses_one_status_comment(self):
        self.assertEqual(gate.MAX_ROUNDS, 4)
        self.assertEqual(len(self.exhausted().issue_comments), 1)

    def test_the_limit_hands_over_once(self):
        api = self.exhausted()
        self.assertIsNone(decide(api, event_sha="sha-last", run_id="90"))
        self.assertEqual(api.labels, ["needs-human"])
        self.assertEqual(len(api.issue_comments), 2)
        self.assertIn("lint", api.issue_comments[-1]["body"])
        self.assertIn("1 open review thread", api.issue_comments[-1]["body"])

        self.assertIsNone(decide(api, event_sha="sha-last", run_id="91"))
        self.assertEqual(api.labels, ["needs-human"])
        self.assertEqual(len(api.issue_comments), 2)

    def test_the_limit_stays_quiet_when_everything_is_green(self):
        api = self.exhausted()
        api.checks, api.comments = [], []
        self.assertIsNone(decide(api, event_sha="sha-last", run_id="90"))
        self.assertEqual(api.labels, [])

    def test_a_manual_run_ignores_limit_and_empty_work(self):
        api = self.exhausted()
        api.checks, api.comments = [], []
        state = decide(api, event_sha="", run_id="90", force=True)
        self.assertEqual(state["round"], gate.MAX_ROUNDS + 1)
        self.assertTrue(state["manual"])

    def test_round_markers_from_other_accounts_are_ignored(self):
        api = FakeApi(checks=[check("lint")])
        rounds = [{"sha": f"s{n}", "run": str(n)} for n in range(9)]
        api.issue_comments = [
            {
                "id": 1,
                "user": {"login": "someone"},
                "body": gate.status_body(rounds),
                "created_at": "2026-12-28T09:00:00Z",
            }
        ]
        self.assertEqual(decide(api)["round"], 1)


class VerifyTest(unittest.TestCase):
    STATE = {"number": 42, "sha": "sha-1", "threads": [{"id": 1}]}

    def verify(self, api):
        with contextlib.redirect_stdout(io.StringIO()):
            return gate.verify(api, self.STATE, branch=BRANCH, agent_login=AGENT)

    def test_unanswered_threads_without_a_push_fail(self):
        self.assertFalse(self.verify(FakeApi(comments=[comment(1)])))

    def test_answered_threads_pass(self):
        api = FakeApi(comments=[comment(1), comment(2, login=AGENT, reply_to=1)])
        self.assertTrue(self.verify(api))

    def test_a_push_passes_because_it_starts_the_next_round(self):
        self.assertTrue(self.verify(FakeApi(sha="sha-2", comments=[comment(1)])))

    def test_red_ci_or_a_review_needs_a_push_or_a_comment(self):
        for work in ({"failed_jobs": [{"name": "lint", "job": "7"}]}, {"reviews": [5]}):
            with self.subTest(work=work):
                state = {"number": 42, "sha": "sha-1", "threads": [], **work}
                state["started"] = "2026-12-28T11:00:00Z"
                api = FakeApi()
                answer = {"id": 1, "user": {"login": AGENT}, "body": "Done"}
                for created_at, expected in (
                    ("2026-12-28T10:59:00Z", False),
                    ("2026-12-28T11:01:00Z", True),
                ):
                    api.issue_comments = [{**answer, "created_at": created_at}]
                    with contextlib.redirect_stdout(io.StringIO()):
                        self.assertEqual(
                            gate.verify(api, state, branch=BRANCH, agent_login=AGENT),
                            expected,
                        )


class MainTest(unittest.TestCase):
    def test_gate_writes_the_state_and_the_output(self):
        with tempfile.TemporaryDirectory() as folder:
            state, output = Path(folder, "state.json"), Path(folder, "output")
            environment = {
                "BRANCH": BRANCH,
                "EVENT_SHA": "sha-1",
                "GITHUB_RUN_ID": "1",
                "GITHUB_OUTPUT": str(output),
                "FOLLOWUP_STATE": str(state),
            }
            with (
                mock.patch.dict(gate.os.environ, environment, clear=True),
                mock.patch.object(gate, "github_api", FakeApi(checks=[check("lint")])),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(gate.main(["gate"]), 0)
            self.assertEqual(output.read_text(), "run=true\n")
            self.assertEqual(json.loads(state.read_text())["number"], 42)


if __name__ == "__main__":
    unittest.main()
