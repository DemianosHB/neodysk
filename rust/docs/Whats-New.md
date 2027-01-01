# What's new

Where to see what changed in each neodysk release.

## Release highlights (plain language)

Every release on the [`rust` branch](https://github.com/DemianosHB/neodysk/tree/rust) publishes a **Highlights** section written for non-technical readers, built from the merged PRs' plain-language release notes:

- **[GitHub releases](https://github.com/DemianosHB/neodysk/releases)** — the highlights plus the technical changelog per version.

## Inside the app

- The **System page** in the neodysk UI shows the running version (image tag) and serves the release notes via `/api/v1/release-notes`.
- Each version is listed once: the plain-language highlights first, then the technical changelog of that version.
- The release notes render their issue and commit references as links; a release-please `, closes [#N](…)` or `, refs [#N](…)` tail joins those links, and a link inside a change’s text shows just its label, instead of raw Markdown (#1039, #1238).
- Measured figures vs the 1.x baselines, with the version they were taken on: [Performance](Performance).

## Versioning

[release-please](https://github.com/googleapis/release-please) cuts the releases on the `rust` branch (`.release-please-config.json`, `.release-please-manifest.json` and `.github/workflows/rust-release-please.yml`). On every push to `rust` it opens or updates a release PR that bumps `rust/version.txt` and prepends `rust/CHANGELOG.md` from the merged Conventional-Commit PR titles; merging that PR creates the tag and a draft GitHub release, which is published as soon as the image can be pulled ([how a release runs](Development#releases)). Crate versions stay `0.0.0` — release-please owns only the product version.

- **Bump rules are standard SemVer:** `feat` bumps minor, `fix`/`perf` bump patch, a breaking change (`!` or `BREAKING CHANGE:`) bumps major.
- **Tags:** stable `vX.Y.Z`, pre-releases `vX.Y.Z-beta.N` (marked as pre-release on GitHub). The older short `v2-beta.NN` and `v2.0.0-beta.11-DemianosN` tags predate release-please and stay as they are.
- **Images:** every Rust-line tag (major version 2 and up) builds and pushes `ghcr.io/demianoshb/neodysk-rust:<tag>` (amd64 and arm64). Both images are started once and have to report healthy before they get a tag. `latest` moves only to the newest **stable** release: a pre-release, or a rebuild of an older release, leaves it where it is. Pin an exact `vX.Y.Z` tag when you want to decide about every update.
- **`rust-dev`** is a development build from a manual workflow run on `rust` — not for daily use.
- The tag build stamps the version into the binary (shown on the System page and in `/api/v1/status`) and embeds the release notes of every Rust-line tag, joined with the changelog, in `/api/v1/release-notes`; `rust/version.txt` is the fallback for local builds.

Choosing a tag for your install: [Updates and backups](Updates-and-Backups#choosing-a-version).

## Roadmap

What the community asked for in December 2026 and how it was built: [Roadmap](Roadmap).
