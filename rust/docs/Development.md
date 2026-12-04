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

With `/dev/fuse` and mount permission:

```sh
cargo test -p infinidysk --test repair_mount -- --ignored
```

With `par2` installed, benchmark repair-under-playback on loopback NNTP:

```sh
cargo run --release --locked -p infinidysk-bench -- --scenario par2-
```

## Fuzzing

The parsers that consume untrusted network input (NZB, bzip2-compressed NZB, indexer XML, yEnc, archive headers) have [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets in [`rust/fuzz/`](../fuzz), a workspace kept out of the main one. With a nightly toolchain and `cargo install cargo-fuzz`:

```sh
cd rust/fuzz
cargo +nightly fuzz run nzb_parse -- -max_total_time=60   # any target works
```

Targets: `nzb_parse`, `nzb_bz2`, `indexer_xml`, `yenc_decode`, `archive_sniff`. The seed corpus lives in `fuzz/corpus/`; commit new interesting inputs there. PR CI only builds the targets (the `fuzz-build` job in `.github/workflows/rust-ci.yml`); nightly 10-minute runs per target live in `.github/workflows/rust-fuzz.yml` and fail on crashes, uploading the reproducer as an artifact.

## UI development

Run the backend and the Vite dev server side by side. Vite proxies API calls to `http://127.0.0.1:3000`; set `BACKEND_URL` to point it elsewhere.

```sh
INFINIDYSK_CONFIG_DIR="$PWD/scrap/config" cargo run -p infinidysk
cd ui && npm ci && npm run dev
```

UI changes follow [`rust/DESIGN.md`](https://github.com/DemianosHB/neodysk/blob/rust/rust/DESIGN.md) (amend it in the same commit when the design changes) and every page must stay usable on mobile.

## Commits

[Conventional Commits](https://www.conventionalcommits.org/): `<type>(<scope>): <short imperative description>`. PR titles describe the change for end users. Non-behavior work (CI, tests, docs, tooling) is `chore(<scope>)`, never bare `docs`/`ci`/`test`. Breaking changes use `!`. Never edit `CHANGELOG.md` by hand (release-please owns it). Push once after the last commit — every push starts a CI run.

Never write media/release titles in commits, PRs, issues, code, tests or docs — redact as `<release-name>` and describe generically.

See [Contributing](Contributing) for the full PR rules.