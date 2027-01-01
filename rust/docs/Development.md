# Development

PRs target the `rust` branch (the 1.x line is archived as `v1-archive`). Read [`rust/AGENTS.md`](https://github.com/DemianosHB/neodysk/blob/rust/rust/AGENTS.md) before changing anything — it is the binding rule set (naming, crates, logging, commits, PRs).

## Setup

Requires [rustup](https://rustup.rs); the toolchain is pinned in [`rust/rust-toolchain.toml`](https://github.com/DemianosHB/neodysk/blob/rust/rust/rust-toolchain.toml). Work from the `rust/` directory.

## Checks

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Local checks verify your change; PR CI (`.github/workflows/rust-ci.yml`) verifies the workspace. Tests use deterministic generated data and a loopback NNTP server — never live Usenet providers in CI.

PR CI runs these jobs in parallel:

| Job | What it runs |
| --- | --- |
| `lint` | `cargo fmt --check` and `cargo clippy --workspace --all-targets -D warnings` |
| `test` | `cargo nextest run --workspace` on SQLite, split into 3 shards (`--partition count:N/3`) that run in parallel |
| `test-sim` | the turmoil network simulation of `crates/nntp/tests/sim.rs` and `crates/stream/tests/sim.rs` (see below) |
| `test-postgres` | only the tests that reach PostgreSQL (selected by `.github/scripts/postgres-test-filter.sh`), against a PostgreSQL 17 service |
| `deny` | `cargo deny` |
| `ui` | `npm audit`, oxlint, the UI build and tests, the i18n check |
| `e2e-build` | the server binary for the browser tests, built once |
| `e2e` | the Playwright browser tests in `rust/ui/e2e` against that binary, split into 2 shards (`--shard=N/2`) that run in parallel |
| `tokio-console` | `cargo check` of the diagnostics build with Tokio's task instrumentation, which no release compiles |
| `workflow-scripts` | the fixture tests in `.github/scripts` (release notes, upstream check, ponytail check, PostgreSQL test filter) and the agent-trigger unit tests in `.github/agent` |
| `ponytail` | every `ponytail:` marker links its tracking issue |
| `ci-passed` | nothing of its own: it fails when any job above failed or was cancelled, and is the one check the branch ruleset should require (see [Releases](#releases)) |

The workflow starts on every PR, because a required check that never starts would block its PR. PRs that change nothing under `rust/`, or only `rust/ui/` or `rust/docs/`, skip the Rust jobs. PRs do not run a release build: clippy type-checks the workspace and the test job builds it, and the Docker workflow builds the release binary on tags. A PostgreSQL test is found by the `INFINIDYSK_TEST_POSTGRES_URL` it reads, so keep such a test in the file (or a module below the file) that reads the variable.

`rust/.config/nextest.toml` configures the `test` job (and a local `cargo nextest run`): the slowest tests carry a higher `priority`, so they start first and the run does not end on one that began late; and `slow-timeout` (30 s period, terminated after four) kills a hung test instead of holding the job. A test that waits on the Arr tasks starts the app with a shortened `arr::Timing` (`Boot::arr_timing`) instead of waiting in real time; production always runs `Timing::default()`. The backup crash tests (`crash_every_step`) run the children of several crash points side by side, each on its own fixture, and check them in step order; no crash point is skipped. When you add a test that takes more than about 20 seconds, shorten it first and add it to the priority list only if it cannot get shorter.

Documentation has its own check: `rust-docs-links.yml` runs `python3 .github/scripts/check-doc-links.py` on every PR that touches a Markdown file and fails on a broken wiki page name, heading anchor or repository path. It is offline, so external sites cannot make it flaky.

PR jobs only restore their caches. `.github/workflows/rust-ci-cache.yml` rebuilds them on every push to `rust`, where every PR can read them; a cache saved inside a PR would be visible to that PR alone.

### Network simulation tests (turmoil)

`crates/nntp/tests/sim.rs` runs the NNTP client on [turmoil](https://github.com/tokio-rs/turmoil)'s simulated network: a player host reads segments from a primary and a backup loopback provider while links partition, stall and recover, so provider outages, failover, breaker cooldowns and playback stall demotion are tested deterministically, without live providers. `crates/stream/tests/sim.rs` does the same for `SegmentReader` playback: seeded fault windows and a seek while a reader plays, and a silent head that a hedge answers long before the reply timeout. The simulation build is selected with a cfg flag, not a Cargo feature, so `--all-features` can never switch the transport of another build. It needs its own target directory because the flag rebuilds the dependency tree:

```sh
cd rust
RUSTFLAGS="--cfg turmoil --cfg tokio_unstable" \
    cargo test -p infinidysk-nntp -p infinidysk-stream --test sim --locked --target-dir target/turmoil
```

A default `cargo test` builds the `sim` targets as empty binaries and changes nothing else: `crates/nntp/src/sim.rs` is the whole seam (the socket type and the clock the breaker, pool, connection and stall demotion count from), the loopback server in `crates/testkit` listens on a simulated listener only under `cfg(turmoil)`, and `core::wait::now_ns` reads the Tokio clock there so every wait stamp follows simulated time. What the two sim tests share — the network settings, the provider hosts, the seeded fault schedule (`Dice`, `Fault`, `schedule`) and the random-seed runner — lives in `crates/testkit/src/sim.rs`, built only under `cfg(turmoil)`. The `test-sim` CI job runs these scenarios on every Rust change; keep new provider-timing code on the `crate::sim` clock so it stays testable there.

Every scenario is deterministic under its seed: the seed fixes the network schedule and, with `tokio_unstable`, every host's scheduler, so a failing seed replays the same reads at the same simulated times. Each sim binary also has an ignored `random_seeds` test that runs the seeded faults on `SIM_SEED` (first seed, default 1) through `SIM_SEED + SIM_RUNS - 1` (`SIM_RUNS`, default 1) and prints a `replay:` command for a failing seed:

```sh
RUSTFLAGS="--cfg turmoil --cfg tokio_unstable" SIM_SEED=42 SIM_RUNS=1 \
    cargo test -p infinidysk-nntp --test sim --locked --target-dir target/turmoil \
    -- --ignored random_seeds --nocapture
```

`.github/workflows/rust-sim.yml` runs those random seeds on a daily schedule and on manual dispatch (never per pull request), capped at 250 seeds per binary, and reports the replay commands of failing seeds in the step summary. It shares the `sim` cache with the `test-sim` job.

With `/dev/fuse` and mount permission:

```sh
cargo test -p infinidysk --test repair_mount -- --ignored
```

With `par2` installed, benchmark repair-under-playback on loopback NNTP:

```sh
cargo run --release --locked -p infinidysk-bench -- --scenario par2-
```

## tokio-console diagnostics build

To see what the server's Tokio tasks are doing while playback stalls, build the diagnostics build and attach the [`tokio-console`](https://github.com/tokio-rs/console) CLI (`cargo install --locked tokio-console`). From `rust/`:

```sh
RUSTFLAGS="--cfg tokio_unstable" INFINIDYSK_CONFIG_DIR="$PWD/scrap/config" \
    cargo run -p infinidysk --features tokio-console --target-dir target/console
```

Then start `tokio-console` in a second terminal. The server serves task data on `127.0.0.1:6669`; set `TOKIO_CONSOLE_BIND` to change it, and `TOKIO_CONSOLE_RETENTION` / `TOKIO_CONSOLE_BUFFER_CAPACITY` to keep more history.

- The port has no authentication.
- The build is slower, so never use it for benchmarks. Release images never include it.
- Resume a paused console before you quit it. While it is paused, the server keeps every task that ends in memory, and it stays paused after the console quits.

For a container, the manually started `rust-diagnostics.yml` workflow builds an image from any branch (`ghcr.io/demianoshb/neodysk-diagnostics`); `docker build --build-arg TOKIO_CONSOLE=1 rust` does the same locally. Set `TOKIO_CONSOLE_BIND=0.0.0.0:6669` and publish the port to the host's loopback only (`-p 127.0.0.1:6669:6669`). With host networking Docker ignores `-p`, so keep the default bind address there. Other containers on the same Docker network can reach the port too.

The console shows a name for each task started with `infinidysk_nntp::spawn_named`: the background loops (`health`, `queue`, `maintenance` and others), the provider connections (`nntp-connection`) and the segment fetches. A `playback-fetch` is the segment a read waits for, a `prefetch` is read-ahead, an `analysis-fetch` belongs to a read that checks data instead of playing it, and a `hedge-fetch` is a second fetch of a slow segment. A fetch keeps the name it started with. Start a new background task with `spawn_named`, so it has a name too. PR CI only compiles this build (the `tokio-console` job).

## Fuzzing

The parsers that consume untrusted network input (NZB, bzip2-compressed NZB, NZB archives, indexer XML, yEnc, NNTP article bodies, archive headers) have [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets in [`rust/fuzz/`](https://github.com/DemianosHB/neodysk/tree/rust/rust/fuzz), a workspace kept out of the main one. With a nightly toolchain and `cargo install cargo-fuzz`:

```sh
cd rust/fuzz
cargo +nightly fuzz run nzb_parse -- -max_total_time=60   # any target works
```

Targets: `nzb_parse`, `nzb_bz2`, `nzb_container`, `indexer_xml`, `yenc_decode`, `nntp_body`, `nntp_listener_cmd`, `archive_sniff`, `archive_headers`, `nested_archive` (the nesting cap and cycle guard), `par2_scan`, `par2_packets`. Under `cfg(fuzzing)` the archive header CRC checks accept every checksum so mutations reach the parsers behind them. The seed corpus lives in `fuzz/corpus/`; commit new interesting inputs there. PR CI only builds the targets (`.github/workflows/rust-fuzz-build.yml`, on PRs that touch `rust/fuzz/`); nightly 10-minute runs per target live in `.github/workflows/rust-fuzz.yml` and fail on crashes, uploading the reproducer as an artifact.

## Security scanning

Besides the compile and test checks, these run on their own workflows, so a scan never lands on the PR path where it would only add wall-clock:

| What | Where | On a finding |
| --- | --- | --- |
| CodeQL over `rust/` | `rust-codeql.yml`, weekly | reports to the Security tab |
| gitleaks over the full history | `secret-scan.yml`, PR and weekly | fails the run |
| `cargo audit` and `cargo deny` | `rust-deps-audit.yml` (dependencies only) and `rust-ci.yml` | fails the run |
| `npm audit --omit=dev` and oxlint over `rust/ui` | `rust-ci.yml`, `ui` job | fails the run |
| Trivy over the published image | `rust-docker-build-push.yml` (reports only) and `rust-image-scan.yml` (weekly) | reports to the Security tab; only the weekly rescan fails |
| zizmor over `.github/workflows` | `rust-actions-audit.yml`, PR and weekly | reports to the Security tab |
| cargo-fuzz targets | `rust-fuzz.yml`, nightly | fails the run, keeps the reproducer |

`cargo audit` covers the crates. Trivy covers what the image adds on top — the `ubuntu:26.04` base, `ffmpeg`, `fuse3` and `postgresql-client` — which no cargo check can see. The scan after a release reports only, because a newly published advisory must not block a release that is already promoted; the weekly rescan of the newest Rust-line image is where a finding turns the run red. Both use `--ignore-unfixed`, so only advisories that have a fix are reported.

The runtime stage upgrades the base image's packages at build time (`apt-get upgrade` in `rust/Dockerfile`) and removes the base image's unused `pebble` binary, so a published image carries the Ubuntu security updates published since the base image was built. A build reuses that layer from the cache: the packages are as old as the last build that ran the step. `ARG PACKAGES_REFRESHED` in the Dockerfile is the dated cache key — move the date to make every later build run the upgrade again, which the weekly `rust-image-scan.yml` findings call for. Only builds of a release tag write that cache, so a `rust-dev` build does not refresh the layer for the next release.

## Releases

Merging the release PR is the only manual step. What follows runs on its own:

1. `rust-release-please.yml` creates the tag and a **draft** release with the changelog.
2. The tag starts `rust-docker-build-push.yml`. Each platform builds its image and pushes it without a tag, then starts the container and waits until its health check passes.
3. Only when both platforms are healthy, the image gets its `vX.Y.Z` tag (and `latest`, for the newest stable release) and a signed build provenance attestation.
4. The same workflow adds the image digest and the SBOMs to the draft and publishes it. That starts `rust-release-notes.yml`, which puts the Highlights on top.

If a platform does not build or does not become healthy, no tag moves and the release stays a draft. If a later step fails, the image is out already and only the release is still a draft. In both cases re-run the failed jobs of `rust-docker-build-push.yml`; for a fix in the code, merge it and release the next version.

Commits that only touch `.github/`, `agents/`, `site/` or `rust/docs/` never reach the changelog and never cause a version bump (`exclude-paths` in `.release-please-config.json`).

Two repository settings belong to this process and are not in the code (Settings → Rules → Rulesets):

- The ruleset for the `rust` branch requires the status check `ci-passed`. Without it, a release PR can be merged while its tests still run.
- A tag ruleset for `v*` restricts creations, updates and deletions, with the release-please GitHub App and the repository admins on the bypass list.

## AI code review

PR-Agent ([`the-pr-agent/pr-agent`](https://github.com/the-pr-agent/pr-agent)) reviews every non-draft PR against `rust` that comes from a branch of this repository. It runs from `.github/workflows/pr-agent.yml` and uses Mistral 5 Flash with high reasoning effort (GLM 5.3 Flash on Mistral's API as fallback) and the maintainer's API key (`MISTRAL_API_KEY` secret). A model call may take up to 5 minutes; after that the fallback model takes over. It posts a review and code suggestions on open, reopen, ready-for-review and every new push; it does not rewrite the PR description. The review rules (which paths to skip, the `rust/AGENTS.md` rules to check) live in `.pr_agent.toml` at the repository root.

Maintainers and collaborators can ask for more in a PR comment: `/review`, `/improve`, `/describe` or `/ask <question>`. Comments from anyone else are ignored, so outside contributors cannot spend the API budget. The workflow runs on `pull_request`, because GitHub blocks `pull_request_target` in public repositories by default. PRs from forks get no secrets there, so they are not reviewed automatically: a maintainer comments `/review` (and `/improve`) on them instead. The workflow never checks out or runs PR code.

PR-Agent uses a dedicated GitHub App installation token instead of the automatic `GITHUB_TOKEN`, so its comments carry their own `[bot]` login. When its run on an `agent/*` branch finishes, `.github/workflows/pr-agent-followup.yml` looks for its open review threads (see below).

## Issue Agent

The agent works on an issue only after someone with triage access sets the `auto` label on it. Opening an issue never starts it, not even for the repository owner. An issue created with the label already set starts it too. For a fresh session, remove the label and set it again.

`.github/workflows/issue-agent.yml` and `.github/workflows/pr-agent-followup.yml` call `.github/agent/trigger.py`. The wrapper starts a dedicated Mistral session and logs the session ID, turn ID and every returned turn state. It keeps waiting after `Running` records. Only `Completed` without a `stop_reason` is success. Issue tasks get 12 turns in each budget and one new budget per workflow attempt; a follow-up session gets 6 turns. A `Completed` turn with `stop_reason="iteration_limit"` and a retryable `Failed` state in a keyed issue session continue in the same session and sandbox while turns remain. The prompts require bounded command output, narrow file reads and small consistent slices without declaring the whole issue done after only one slice.

For issue tasks, the session idempotency key contains the issue number and `GITHUB_RUN_ID`. Turn keys contain the budget and turn number and stay stable across attempts. Attempt N permits N budgets. **Re-run failed jobs** keeps the run ID, replays earlier keyed turns without starting them again and then uses fresh keys for the additional budget. This also resolves an uncertain network start without duplicating the turn. A new `auto` label event creates a new run ID and starts a fresh session instead of reusing a completed or cancelled key. If another turn is active, the wrapper waits for it. It does not duplicate a turn that completed successfully; after an iteration limit or retryable failure it retries its own keyed start. This follows Mistral's [session start](https://docs.mistral.ai/studio/agents/reference/agent#agent-start_session) and [turn idempotency](https://docs.mistral.ai/studio/agents/reference/session-and-turn#sessionstart_turn) semantics.

After all available budgets are exhausted or a client/network failure interrupts the wait, a keyed issue session stays open and the job fails so that **Re-run failed jobs** can resume it. Success, non-retryable terminal states and all unkeyed or follow-up sessions are cancelled in `finally`. A terminated or missing keyed session fails with a request for a new workflow run. Cleanup failures are logged and never replace an in-flight turn exception. A hard GitHub job kill can leave the durable turn running; re-running the same workflow handles the resulting `Busy` state.

The 120-minute workflow timeout remains the cost bound, so one attempt is not a guarantee for an arbitrarily large issue. Mistral's default [session limits](https://docs.mistral.ai/studio/agents/learn/where-it-runs/session-lifecycle#session-limits) end a deployed session after 24 hours and release its sandbox compute after 4 hours idle. A later turn then gets a new empty sandbox. After cancellation or session expiry no new turn can resume the session. Sandbox release deletes the unpushed working tree; only already pushed Git state remains available for a fresh session.

An issue run succeeds only with a visible result: `.github/agent/verify_issue.py` fails the job when the agent neither opened or updated the pull request of `agent/issue-<number>` nor commented on the issue.

### Follow-up rounds

A push to an `agent/*` branch is reported by two workflows, **Rust CI** and **PR Agent**. Each starts the follow-up workflow when it finishes, and `.github/agent/followup_gate.py` lets only the last one through. A session therefore sees the complete CI result and all review comments, and a push costs at most one session. The gate hands over only failed checks and bot threads without a later reply of the agent. Without open work no session starts.

After 4 rounds the gate stops, adds the `needs-human` label and comments what is still open. The rounds are counted in one status comment on the pull request. For another round, or to have a human review addressed, run **Issue Agent PR follow-up** by hand with the head branch; a manual run ignores the limit. A session that leaves its threads unanswered without pushing fails the job.

### Compile check in the sandbox

The agent runs clippy and the tests of changed crates before it pushes, through `.github/agent/sandbox-check.sh`. A bash call of the agent lasts only a few minutes, so `start` runs cargo detached and `wait` reports the state in short steps. Without a C compiler in the sandbox the script reports `UNAVAILABLE`, and the agent leaves the check to CI. The agent's own rules live in `agents/issue-worker/main.py`; a change there takes effect only after the **Deploy Issue Agent** workflow ran.

### A separate GitHub account for the agent

The agent acts as the GitHub user connected to the Mistral account that owns `MISTRAL_API_KEY`. By default this is the repository owner, so the automation cannot tell the owner's comments from the agent's. With a machine account connected there, set the repository variable `ISSUE_AGENT_LOGIN` to its login. Give it write access, not admin.

### Tests

The tests in `.github/agent/test_*.py` run in the `workflow-scripts` job. `test_trigger.py` uses SDK fakes. It covers repeated `Running` records, bounded continuation, run-scoped session keys, stable turn keys, budget replay on re-run, uncertain starts, resumable and cancelled sessions, `Busy` handling, terminal failures, prompt output limits and cleanup after exceptions. No test starts a paid Mistral session.

## UI development

Run the backend and the Vite dev server side by side. Vite proxies API calls to `http://127.0.0.1:3000`; set `BACKEND_URL` to point it elsewhere.

```sh
INFINIDYSK_CONFIG_DIR="$PWD/scrap/config" cargo run -p infinidysk
cd ui && npm ci && npm run dev
```

The UI has its own checks, and PR CI runs them in the `ui` job:

```sh
cd rust/ui
npm ci
npm run lint
npm run build && npm test
```

The linter is [oxlint](https://oxc.rs/docs/guide/usage/linter) rather than ESLint: `typescript-eslint` needs the JavaScript compiler API (`createSourceFile` and friends), and `typescript@7` ships only a launcher for the native binary. The rules that fail the run are the security-relevant ones — `no-eval`, `no-new-func`, `no-script-url`, `react/no-danger`, `react/no-danger-with-children`, `react/rules-of-hooks`, `unicorn/no-document-cookie`. Everything else the linter knows about reports as a warning, so pre-existing findings do not block a PR. `npm audit --omit=dev --audit-level=high` runs in the same job and fails on a high or critical advisory in a production dependency, because only those reach the bundle.

### Browser tests (Playwright)

`rust/ui/e2e` drives the real UI against the real server: every test starts its own `infinidysk` binary on an empty folder inside the test's output folder (SQLite, no FUSE mount) and a small static server that serves `ui/dist` and proxies `/api`, so a flow can set up an instance without leaking into the next test. The server's environment is a fixed list — nothing is inherited but `PATH` — with the config, mount, STRM, temp and home folders inside the test folder, FUSE and media analysis off, and its port read from the server's own `listening` log line, so a test cannot get another process's port. A missing binary, or a `ui/dist` older than the UI source, fails with one line. The browser of a test reaches that server and nothing else: a context route stops a request to another origin, and a proxy that leads nowhere catches what a route does not see, a redirect hop (`e2e/guard.ts`, proven by `e2e/guard.spec.ts` with two loopback listeners and no binary). Specs ask the server through `api()`, never `page.request`, which goes through the context's proxy and ends in the sink. The suites cover the first-run wizard, Settings (providers, persisted and masked settings), sign-in and lockout, navigation and layout walks over the page table (`e2e/routes.ts`), and an axe accessibility check of the main pages. The provider connection check is stubbed in the browser, so no test talks to Usenet. PR CI builds the server once (`e2e-build`), runs the tests in two `e2e` shards with one worker per core, and uploads each shard's report, traces and screenshots when a test fails. Traces carry DOM snapshots and no screencast, which every test would pay for.

```sh
cd rust && cargo build -p infinidysk      # the tests start rust/target/debug/infinidysk (INFINIDYSK_BIN overrides)
cd ui && npm ci && npm run build          # the tests serve ui/dist
npx playwright install chromium           # once; CHROMIUM_PATH=<chrome binary> uses a browser you already have
npm run test:e2e                          # add `-- e2e/auth.spec.ts` for one file, `--ui` to debug
```

A flaky test fails the run in CI (`failOnFlakyTests`, one retry tells a flaky test from a broken one). A test that cannot be fixed yet goes in quarantine, never retried until green: two annotations, `issue` with the link to its issue and `quarantine-until` with an end date (`YYYY-MM-DD`) at most 14 days away. It is skipped until that date and fails after it. A failed test keeps its folder — trace, screenshots and the server's `server.log` — and CI uploads them; a passing test's folder is removed.

The newer specs name a control by its message ID through `e2e/messages.ts`, which reads the English catalog, so a wording fix changes no test and a renamed key fails with its name.

The screenshots on the docs and the website come from the same harness: `npm run screenshots` (in `rust/ui`, same prerequisites) starts a throw-away instance, fills it with made-up providers and activity, and writes dark-theme PNGs to `site/public/screenshots/`. The docs reference them by their `https://neodysk.stream/screenshots/<name>.png` URL, so they render in the wiki and on the site alike. Regenerate them when a page they show changes visibly, and keep real media or release names out of the made-up data.

A UI PR that fixes a flow bug adds or extends a test here. An accessibility finding the axe check reports is fixed in the same PR.

UI changes follow [`rust/DESIGN.md`](https://github.com/DemianosHB/neodysk/blob/rust/rust/DESIGN.md) (amend it in the same commit when the design changes) and every page must stay usable on mobile.

## Commits

[Conventional Commits](https://www.conventionalcommits.org/): `<type>(<scope>): <short imperative description>`. PR titles describe the change for end users. When a PR has a single commit, its subject is the PR title, or the changelog lists the change twice. Non-behavior work (CI, tests, docs, tooling) is `chore(<scope>)`, never bare `docs`/`ci`/`test`. Breaking changes use `!`. Never edit `CHANGELOG.md` by hand (release-please owns it). Push once after the last commit — every push starts a CI run.

Never write media/release titles in commits, PRs, issues, code, tests or docs — redact as `<release-name>` and describe generically.

See [Contributing](Contributing) for the full PR rules.