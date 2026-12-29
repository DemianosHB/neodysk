import contextlib
import io
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).parent))

import verify_issue  # noqa: E402

SINCE = "2026-12-27T15:01:42Z"
BEFORE, AFTER = "2026-12-27T15:00:00Z", "2026-12-27T15:09:00Z"


class FakeApi:
    def __init__(self, pulls=(), comments=()):
        self.pulls, self.comments = list(pulls), list(comments)

    def get_all(self, path):
        if path.startswith("pulls?"):
            assert "head=DemianosHB:agent/issue-7&" in path and "state=all" in path
            return self.pulls
        assert path.startswith("issues/7/comments")
        return self.comments


def has_result(**state):
    with contextlib.redirect_stdout(io.StringIO()):
        return verify_issue.has_result(FakeApi(**state), "7", SINCE, "DemianosHB")


class VerifyIssueTest(unittest.TestCase):
    def test_a_run_without_pull_request_or_comment_has_no_result(self):
        self.assertFalse(has_result())

    def test_a_new_or_updated_pull_request_is_a_result(self):
        self.assertTrue(has_result(pulls=[{"number": 1, "updated_at": AFTER}]))
        self.assertFalse(has_result(pulls=[{"number": 1, "updated_at": BEFORE}]))

    def test_only_a_new_comment_of_the_agent_is_a_result(self):
        def by(login, at):
            return [{"user": {"login": login}, "created_at": at}]

        self.assertTrue(has_result(comments=by("DemianosHB", AFTER)))
        self.assertFalse(has_result(comments=by("DemianosHB", BEFORE)))
        self.assertFalse(has_result(comments=by("someone", AFTER)))


if __name__ == "__main__":
    unittest.main()
