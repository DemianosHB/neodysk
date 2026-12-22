# AGENTS.md

Rules for AI agents working on **infinidysk 2.x**, the from-scratch Rust rewrite on `main`. Write the name lowercase, `infinidysk`, even at the start of a sentence. Never "InfiniDysk".

## What this project is

A Usenet-backed virtual filesystem. It imports NZBs from Sonarr/Radarr through a **SABnzbd-compatible API** and serves the media through a **native FUSE mount** and **WebDAV**, streaming directly from Usenet providers without downloading files to disk.

Target: a single Rust binary (tokio, axum, rustls, `infinidysk-fuse`, sqlx on SQLite + PostgreSQL) with an embedded React + Vite SPA, shipped as a Linux x64/arm64 Docker image on `ubuntu:26.04` (glibc; no musl/Alpine). macOS is for development and benchmarking only. No Windows.

## Load on demand

These files are binding. Read each one only when the task needs it.

| When | Read |
|------|------|
| Adding or moving crates, adding cross-crate dependencies, or changing NNTP, stream, pool, permit or prefetch code | [`.agents/skills/infinidysk-crates/SKILL.md`](.agents/skills/infinidysk-crates/SKILL.md) |
| Writing a commit message, creating a PR or editing a PR title | [`.agents/skills/infinidysk-commits/SKILL.md`](.agents/skills/infinidysk-commits/SKILL.md) |
| Addressing PR-Agent, Code Quality or code scanning findings | [`.agents/skills/infinidysk-review-triage/SKILL.md`](.agents/skills/infinidysk-review-triage/SKILL.md) |
| Adding or changing UI in `ui/` | [`DESIGN.md`](DESIGN.md) |
| Writing or reviewing Rust, when the `rust-skills` skill is installed | Its `SKILL.md` once per session (it is one file behind several symlinked paths), then only the relevant `rules/` files |

## The C# 1.x code on `v1` (specification)

The C# 1.x code is archived on the [`v1-archive`](https://github.com/DemianosHB/neodysk/tree/v1-archive) tag, checked out at `../infinidysk` when present. It is no longer maintained. The plan cites its files as `infinidysk:<path>`.

- Read C# source and tests as a **specification**. Write idiomatic Rust. No line-by-line ports.
- **Never modify** the archived 1.x line from a task on `rust`. If it is not checked out, read it with `gh` (`?ref=v1-archive`).
- Behavior that must stay **identical**: SAB API (`/api?mode=…`) and WebDAV paths/semantics (`/view`, `/content`, `/nzbs`, `/.ids`, `/completed-symlinks`). Everything else (schema, blob format, admin API, env vars, UI) is new.
- Starting points: `backend/Clients/Usenet/` (NNTP pool, circuit breaker), `backend/Streams/`, `backend/Queue/`, `backend/Api/SabControllers/`, `backend/WebDav/`, `backend/Database/Models/`, `backend.Benchmarks/`, `docs/reference/sabnzbd-api.md`, `docs/reference/rfc3977.md`.

## Upstream ports (infinidysk/infinidysk `main`)

Port upstream features and bugfixes **idiomatically, never 1:1**. After the 2.x split the `rust` branch diverged from upstream `main`: the health crate grew its own scan module, benchmark gate, event notifications, streaming-triggered PAR2 repairs and aging media analysis; the db crate has fork-only tables and APIs (watchtower, unlinked files, …); the UI schema is larger than upstream's. A mechanical `git apply -3` of an upstream patch therefore clobbers fork code — #356/#357 showed fork `pub fn`s and UI endpoints vanishing and merge joins breaking syntax.

When porting an upstream-check issue (label `upstream`):

- Port the **behavior** per file, adapted to the fork's structures; every fork change in a touched region stays.
- The db crate's modules are named like upstream's (`arr`, `files`, `handoffs`, `health`, `history`, `items`, `library`, `maintenance`, `media_probe`, `queue`), so an upstream `db/src/<module>.rs` change lands in the same file here; fork-only code lives in the fork's own modules (`watchtower`, `warden`, `unlinked`, …).
- Migrations take the fork's next free number (upstream's are taken), and new tables go into `transfer.rs`'s `TABLES`/`PARENTS`.
- Keep the fork's tests for touched code and port upstream tests where they fit the fork's helpers; upstream tests are a specification, not a file to copy.
- Verify locally with `cargo fmt --all --check` and the affected crates' tests before pushing.
- Add the trailer `Upstream: #<upstream PR>` to the commit message. The upstream check counts a change as ported only when a commit subject or this trailer names it; a mention elsewhere in the body does not count.

## Companion repo and scratch space

Policies, plans, research, benchmark results and the maintainer workflow live in the private [`infinidysk/infinidysk-lab`](https://github.com/infinidysk/infinidysk-lab) at `../infinidysk-lab`, cited as `infinidysk-lab:<path>`. When it is present, read its `AGENTS.md` too. Contributors without access can ignore those references.

`scrap/` is gitignored scratch space for notes, logs and files that must not be committed.

**Keep long command output out of the context.** Send cargo, test, docker and benchmark output to a log under `scrap/<task>/` and read back only the tail or the failing lines (`tail -40`, `grep -E '^(error|warning)|FAILED|panicked'`). This applies to background commands too: their full output returns when they finish.

## Scope rule

Nothing that talks to a Usenet provider ships until everything that talks to a provider is Rust. Rust v1 covers: streaming engine, queue (NZB, stored RAR4/RAR5/7z members, multipart, PAR2 verify + repair), health + repair, SAB API, symlink import, WebDAV, FUSE, SQLite + PostgreSQL, auth, and a one-time importers from C# `/config`, altmount and Decypharr Usenet libraries (symlinks and signed STRM files).

**Out of v1** (do not build unless asked): on-disk segment cache, STRM, Stremio/addon routes, Watchtower, search, search profiles, indexers, Prowlarr, metrics DB, rclone RC, Arr monitoring, Preflight, Warden, transfer connections (connection management likely returns to a single shared provider pool; final design follows prior-art research).

## Project principles

- **SABnzbd is the truthstone.** When deciding how strict NZB validation, bounds and constraints are: if SABnzbd can download it, so can we. Do not reject inputs SABnzbd accepts. The one exception is streaming: compressed archive content is not playable (stored members only); detect it and fail it cleanly instead of rejecting the NZB on parse.
- **Arr config is a list of instances, not a list per Arr.** Config holds one `arr_instances` list; each instance carries a type profile (`sonarr`, `radarr`, `lidarr`, …). Arr-specific behavior lives behind the profile so new Arr types are additive. Never add `sonarr: […]` / `radarr: […]` style per-type lists.
- **Caching is global, one layer below delivery.** When caching lands, it is a single app-wide cache at the shared base layer (segment/stream level, under `vfs`) that serves FUSE, WebDAV and STRM alike. No per-delivery-method caches (no WebDAV-only segment cache, no rclone-style cache in front of WebDAV). Without rclone there is no double caching to work around, so do not build one.
- **Blobs carry their own schema version.** Every metadata blob stores a schema version inside the blob itself, so readers know which features that blob supports. New data means a new version; readers keep handling older versions (feature-gate on the stored version) instead of assuming the latest layout or rewriting old blobs.
- **Old pointer formats retire; they are not supported forever.** A change to what we write outside our database (STRM URLs, symlink targets), or a C# format we import, ships with a background rewrite, a usage counter on the old form and a retirement condition (a full rewrite pass plus a quiet period with no use). Code that reads a C# format lives behind a flag the importer sets and is deleted with the importer.
- **Providers come from a managed catalog; backbone replaces storage groups.** We ship a managed list of known providers, each profile carrying hostname, port and `backbone`. Users add a provider by picking a profile; hostname, port and backbone come from it. Providers sharing a `backbone` behave like the old storage groups, but the grouping is not user-configurable; there is no storage-group setting. The catalog lives in `providers/` (one TOML file per provider, backbones in `providers/backbones.toml`), is validated and embedded by `crates/nntp/build.rs`, and is community-maintained. Users may skip the profile and enter a custom hostname and port; a custom provider may pick a backbone from the catalog but never type a new one, and without a pick it is its own group.
- **Data and throughput use decimal bytes.** KB, MB, GB and TB are 10³, 10⁶, 10⁹ and 10¹² bytes, and speeds are shown in MB/s (bytes, not bits; 1000 MB/s ≈ 8 Gbit/s). Never show MiB/GiB or Mb/Mbit in the UI, logs or user-facing settings. API fields that carry a unit say so (`_bytes`, `_mb`, `_mb_per_s`, `_bps` for bytes/s). Exceptions: SAB API fields keep the meaning SABnzbd gives them, and internal buffer sizes in code may be powers of two.
- **Unowned and unlinked, never "orphan".** An *unowned* file is one no Arr instance imported; an *unlinked* file is one no symlink or STRM file in a library folder points to and that is no longer in the download history. Use these words in code, config, API, UI and docs; "orphan" is ambiguous and is not used (C# config keys the importer reads keep their names).
- **Cascade routing is always on; priority levels are pools.** No toggle. Each provider has a priority number; providers with the same priority form one pool, and the next level is tried only after a level misses. The UI edits this with a drag-and-drop priority editor that moves providers between levels.
- **The UI follows [`DESIGN.md`](DESIGN.md).** It is the style source of truth for `ui/` (React + Vite, shadcn/ui on Tailwind): tokens, colors, typography, components and patterns. Read it before adding or changing UI, and amend it in the same commit when the design changes. Keep every page usable on mobile.
- **UI text is translated from one English catalog.** Components use message IDs, and the English text lives in `ui/src/locales/en/translation.json`. A feature PR writes the English text there and the German and French text in their catalogs (see the next rule); any other language never holds a feature up. Text the server writes stays English. The rules are in [`DESIGN.md`](DESIGN.md) › Copywriting › Translations.
- **Every UI change has to be translatable.** No new user-visible text is written directly in a component. The change adds a message ID and its English entry to `ui/src/locales/en/translation.json` in the same commit. That covers headings, labels, hints, placeholders, buttons, table columns, empty and error states, toasts, dialog titles and `aria-label`s. When the screen is already translated, the German and French entries in `ui/src/locales/de/translation.json` and `ui/src/locales/fr/translation.json` land in the same PR, and a key whose English meaning changes gets a new ID so no language keeps a stale text. A visible string built from `+`, `{" "}` or a template literal is a defect: it gets one message with placeholders, and a count gets a plural message. `npm run i18n` has to pass with no hardcoded string reported. A file stays in `lint.ignore` only while it is being converted, so a change to such a file either finishes the conversion or leaves the file untouched. Test this by asking one question: could this screen be shown in another language without editing code?
- **Every new setting updates the recommendations analyzer.** A setting added to `crates/infinidysk/src/config.rs` and shown in the UI also lands in `crates/infinidysk/src/recommendations.rs` in the same PR: a curated rule when the setting has a recommended on/off or a known-good range, otherwise the generic numeric thresholds pick it up automatically. Extend the analyzer's unit tests with the new rule, and the recommendations page needs no change beyond its message IDs.

## Explaining code and systems

When explaining code or systems to the maintainer, use Simple Technical English. Short sentences. One idea per sentence. Use the domain words that already exist in the code instead of inventing abstractions for them.

## Rust guidelines

The maintainer's Rust rules are in the private [`hoivikaj/rust-skills`](https://github.com/hoivikaj/rust-skills) (see Load on demand). Contributors without access can ignore it. The project rules below are binding either way and override rust-skills where they differ.

- Workspace with crates under `crates/<short-name>` (folder `crates/nntp`, package `infinidysk-nntp`); each crate inherits `[workspace.package]`, sets `[lints] workspace = true`, and takes shared dependency versions from `[workspace.dependencies]`. The product binary is `crates/infinidysk`. Dependencies point downward only. Parsers do no I/O. No traits just for mocking.
- Release profile: `lto = "fat"`, `codegen-units = 1`, panic **unwind** (never `abort`; the streaming invariants need catchable callback panics).
- Clippy: `pedantic` baseline minus noisy lints plus selected nursery lints, all set in the root `Cargo.toml`. Prefer fixing over `#[allow]`; any `#[allow]` needs a one-line reason.
- Edition 2024, toolchain pinned in `rust-toolchain.toml`.
- Outbound HTTP goes through `infinidysk-http` (`crates/http`): `client()` returns cached clients that follow the proxy setting, `read_bounded` / `read_complete` cap response bodies, and `get_policed` downloads a URL a third party handed us under the `policy` network safety rules (SSRF). `reqwest::Client::new` and `Client::builder` are `disallowed-methods` in `clippy.toml`; a deliberate exception carries `#[allow(clippy::disallowed_methods)]` with a one-line reason. Errors never contain the URL (it can hold an API key).
- Product version lives in `version.txt` (owned by release-please); crate versions stay `0.0.0`.
- Mark deliberate corner-cutting with a `ponytail:` comment naming the ceiling and the upgrade path.
  Ponytails are maintained in the collection issue
  [#353](https://github.com/DemianosHB/neodysk/issues/353) and nowhere else: it is the index
  **and** the tracker, carrying each marker's file, ceiling, upgrade path and state. Adding,
  removing, re-linking or resolving a marker updates #353 **in the same PR**. A marker never gets
  a tracking issue of its own — a new marker is recorded in #353, and an issue that only tracks
  one is transferred into #353 and closed. Write the marker as `ponytail: …` with `(#353)` on its
  own line or the next one, so the `ponytail` CI job sees the link; a broader issue that owns the
  work (#93, #108, an upstream one) may stand there instead.
- `unsafe` only in crates that need it for FFI or SIMD intrinsics (allocator, for glibc `malloc_trim`), which opt in with `#![allow(unsafe_code)]`; every block needs a `// SAFETY:` comment (enforced by clippy).
- No `unwrap` / `expect` outside tests and provably infallible cases (state the proof in the `expect` message).
- `thiserror` in library crates, `anyhow` only at the binary edge.
- `tracing` with structured fields. Never log secrets (provider passwords, API keys, WebDAV credentials).
- Encode streaming lifecycle invariants as types and `Drop` guards, not conventions (see `infinidysk-crates`).
- Tests use deterministic generated data and a loopback NNTP server. Never require live Usenet providers in CI.

### Performance

Playback performance has priority over memory usage. Never trade throughput or prefetch for lower memory without explicit approval. Benchmarks port the C# scenarios with the same corpus seed (1025) and metric names; Rust must match or beat the C# baselines before any release.

## Logging: stack dumps vs human-friendly events

Known failures (provider errors, missing articles, timeouts, auth failures, missing `/dev/fuse`, …) log as **one human-friendly warning** with a `reason` field and no backtrace. Full error chains/backtraces are for unexpected errors only (optionally `debug!` the chain for known failures). An unhandled stack dump for a known failure is a defect; a remediation plan must include the logging fix.

## Commits and PRs (required)

- [Conventional Commits](https://www.conventionalcommits.org/) for commits and PR titles: `<type>(<scope>): <short imperative description>`. release-please reads them.
- PR titles describe the change for **end users**; commit messages carry the technical detail.
- Non-behavior work (CI, tests, docs, `AGENTS.md`, skills, tooling) is `chore(<scope>)`; never bare `docs` / `ci` / `test`. Breaking changes use `!`. Never edit `CHANGELOG.md` by hand.
- Every PR updates the documentation it affects **in the same PR**: the root `README.md` (the only product README; `rust/README.md` is a pointer to it) and the wiki pages at https://github.com/DemianosHB/neodysk/wiki that the change touches. This is mandatory for every PR, including code-only PRs that change user-facing behavior; the checklist in `.github/PULL_REQUEST_TEMPLATE.md` enforces it. All wiki pages live in `rust/docs/` in this branch and are published to the wiki by `.github/workflows/rust-wiki-sync.yml` on merge to `rust` — update them by editing the file under `rust/docs/` in the PR, never directly in the wiki UI. The same applies to the public website in `site/`: its `/docs/` pages are generated from `rust/docs/`, but the hand-written pages in `site/src/pages/` must be checked for staleness in every PR and updated in the same PR (see the root `AGENTS.md`).
- When a task makes several commits, push once, after the last commit. Every push starts a CI run, so do not push between commits.
- Types, scopes and examples: `infinidysk-commits` (see Load on demand).

### Local checks

Local checks verify the change. PR CI verifies the workspace.

- For Rust changes, run `cargo fmt --all --check` and the smallest test that exercises the changed behavior. For UI changes, run `npm run lint` in `rust/ui` as well. For docs-only changes, skip builds and tests.
- Reuse a passing local result while its inputs are unchanged. Committing, pushing, opening a PR, or editing its description is not a reason to rerun a check.
- Leave workspace-wide Clippy, the full test suite, dependency checks, and production builds to PR CI. Run a broader check locally only when the maintainer asks, when diagnosing a specific failure, or when CI does not cover the behavior you need to verify. PR CI runs the full suite via `cargo nextest run --workspace --locked` (no release build; see `rust/docs/Development.md` for the jobs and their caches); locally, plain `cargo test` remains the tool. Coverage is its own weekly workflow (`.github/workflows/rust-coverage.yml`), not part of PR CI: instrumenting the suite doubled the per-PR test time.
- In the PR test plan, distinguish checks passed locally from checks left to CI. Do not report pending checks as passed.

### Tests and coverage

- Coverage never regresses: a PR must not lower the line coverage of any file it touches, and new code ships with tests in the same PR. The per-file backfill targets for the current low-coverage backlog live in [#200](https://github.com/DemianosHB/neodysk/issues/200), not here.
- Every PR that adds or changes tests states the before/after line coverage of the touched files in the PR description. Run `cargo llvm-cov` locally. No PR run produces coverage numbers: the `rust-coverage-lcov` artifact comes from the weekly run of `.github/workflows/rust-coverage.yml`, and a manual dispatch of that workflow measures whichever branch it runs on.

- The UI has a Playwright browser suite in `ui/e2e` (`npm run test:e2e`, the `e2e` CI job; how to run it locally is in the Browser tests section of `docs/Development.md`). A UI PR that fixes a flow bug (setup wizard, Settings, sign-in) adds or extends a test there. Tests run against the real binary; stub only what cannot run in CI (the provider connection check) or what the test is about (an injected failed save), never `/api` to make a UI bug pass.

### Fuzzing

The parsers that consume untrusted network input (NZB, bzip2-compressed NZB, NZB archives, indexer XML, yEnc, NNTP article bodies, archive headers) have cargo-fuzz targets in `fuzz/`, a workspace kept out of the main one. With a nightly toolchain and `cargo install cargo-fuzz`:

```sh
cd rust/fuzz
cargo +nightly fuzz run nzb_parse -- -max_total_time=60   # any target works
```

Targets: `nzb_parse`, `nzb_bz2`, `nzb_container` (archived NZB uploads), `indexer_xml`, `yenc_decode`, `nntp_body` (the NNTP body framer, whole input vs. every chunking must give the same outcome), `nntp_listener_cmd` (the NNTP listener's command parser: no panic, accepted message ids are valid, padding with spaces changes nothing), `archive_sniff`, `archive_headers` (RAR4/RAR5/7z, whole input vs. windowed reads must agree), `nested_archive` (crafted member-path trees: the depth cap and the cycle guard hold), `par2_scan` and `par2_packets` (PAR2 packet scanning, chunked vs. whole reads, repair setup). Under `cfg(fuzzing)` the archive crate's `crc_ok` accepts every checksum, so mutations reach the parser logic behind header CRCs; it is compiled out of normal builds. The seed corpus lives in `fuzz/corpus/` (kept byte-exact by `.gitattributes`, each seed under 16 KB); commit new interesting inputs there. PR CI only builds the targets (`.github/workflows/rust-fuzz-build.yml`); nightly 10-minute runs per target live in `.github/workflows/rust-fuzz.yml` and fail on crashes, uploading the reproducer.

## Never write media titles

We cannot verify which media is public domain. **Never** write movie, show, episode, album, book, or release/NZB names in commits, PRs, issues, comments, code, test names, fixtures, docs, or pasted logs. Redact as `<release-name>` and describe generically ("stored RAR5 episode", "obfuscated 7z season pack").

## Never merge pull requests

Agents never merge PRs, in this repo or any infinidysk repo: no `gh pr merge`, no UI/API merge, no auto-merge. Opening the PR and reporting its URL ends the handoff. Never force-push shared branches or amend pushed commits.

## Addressing reviews

When you address PR-Agent, Code Quality or code scanning findings, follow `infinidysk-review-triage` (see Load on demand). In short: reply to and resolve every thread, triage every open alert, and never dismiss a review just to bypass protection.
