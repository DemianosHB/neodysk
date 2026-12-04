# What's new

Where to see what changed in each neodysk release.

## Release highlights (plain language)

Every release on the [`rust` branch](https://github.com/DemianosHB/neodysk/tree/rust) publishes a **Highlights** section written for non-technical readers, built from the merged PRs' plain-language release notes:

- **[GitHub releases](https://github.com/DemianosHB/neodysk/releases)** — the highlights plus the technical changelog per version.

## Inside the app

- The **System page** in the neodysk UI shows the running version (image tag) and serves the release notes via `/api/v1/release-notes`.
- The **Performance** page is refreshed once per release with measured figures vs the 1.x baselines: [Performance](performance).

## Versioning in short

- Stable releases are tagged `v2.x.y` and published as image tag `latest`.
- Pre-releases are `v2.x.y-beta.N` (image tags `v2-beta.NN`-style) and are marked as pre-release on GitHub.
- `rust-dev` is a development build from the `rust` branch — not for daily use.

Details: [Updates and backups](Updates-and-Backups) → Choosing a version, and [Fork vs upstream](Fork-vs-Upstream) → Images and tags.

## Roadmap

What the community asked for next, prioritized: [Roadmap](Roadmap).
