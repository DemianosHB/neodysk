"""Fail an issue run that ended "successfully" without a visible result.

A completed agent turn only says that the model stopped. The run has a result
when the agent opened or updated the pull request of `agent/issue-<number>`,
or commented on the issue, since the event that started the run.
"""

import os
import sys

import github_api
from github_api import OWNER


def has_result(api, issue: str, since: str, agent_login: str) -> bool:
    pulls = api.get_all(f"pulls?head={OWNER}:agent/issue-{issue}&state=all")
    if any(pull["updated_at"] >= since for pull in pulls):
        print(f"Pull request found for issue #{issue}.")
        return True
    if any(
        item["user"]["login"] == agent_login and item["created_at"] >= since
        for item in api.get_all(f"issues/{issue}/comments")
    ):
        print(f"The agent commented on issue #{issue}.")
        return True
    print(
        f"::error::The agent finished without a pull request or a comment on "
        f"issue #{issue}. Remove and re-add the 'auto' label for a new attempt."
    )
    return False


if __name__ == "__main__":
    sys.exit(
        0
        if has_result(
            github_api,
            os.environ["ISSUE_NUMBER"],
            os.environ["SINCE"],
            os.environ.get("AGENT_LOGIN") or OWNER,
        )
        else 1
    )
