# neodysk-issue-agent

Mistral managed agent that autonomously works new GitHub issues of
DemianosHB/Neodysk: clones the repo in a MistralSandbox, implements the
issue, runs cargo fmt, clippy and the tests of changed crates in the sandbox
(through `.github/agent/sandbox-check.sh`) and opens a pull request against
`rust`. The full test suite runs in GitHub CI.

Deploy: run the `Deploy Issue Agent` workflow (Actions tab) with the
`MISTRAL_API_KEY` secret in place. Deploy again
after every change to `main.py`; a merge alone does not update the agent.
Trigger per issue: see
`issue-agent.yml` in the repository root's workflows.

Docs: https://docs.mistral.ai/studio/agents
