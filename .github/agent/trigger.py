import asyncio
import os

from mistralai import agents


async def main() -> None:
    number = os.environ["ISSUE_NUMBER"]
    title = os.environ["ISSUE_TITLE"]
    body = os.environ.get("ISSUE_BODY") or "(no issue body)"
    url = os.environ["ISSUE_URL"]

    agent = agents.Agent.load_from(agent_name="neodysk-issue-agent")

    prompt = (
        f"Work on GitHub issue #{number}: {title}\n"
        f"Issue URL: {url}\n\n"
        f"Issue body:\n{body}\n\n"
        "Follow your instructions exactly: clone the repo, create branch "
        f"`agent/issue-{number}`, read AGENTS.md and rust/AGENTS.md first, "
        "implement, run cargo fmt/clippy/test, then open a pull request "
        f"against `rust` and comment the PR link on issue #{number}."
    )

    # Background pattern: start_session + send_message, then exit.
    # The turn keeps running on Mistral; the result comes back as PR
    # plus a comment on the issue.
    session = await agent.start_session()
    await session.send_message(prompt)
    print(f"Session {session.id} started for issue #{number}; agent is working.")


if __name__ == "__main__":
    asyncio.run(main())
