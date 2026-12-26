# neodysk-issue-agent

Mistral managed agent that autonomously works new GitHub issues of
DemianosHB/Neodysk: clones the repo in a MistralSandbox, implements the
issue, runs cargo fmt/clippy/test and opens a pull request against `rust`.

Deploy: run the `Deploy Issue Agent` workflow (Actions tab) with the
`MISTRAL_API_KEY` secret in place. Trigger per issue: see
`issue-agent.yml` in the repository root's workflows.

Docs: https://docs.mistral.ai/studio/agents
