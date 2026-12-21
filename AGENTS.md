# AGENTS.md

This branch (`rust`) contains only the Rust port under [`rust/`](rust/); the C# 1.x
tree does not exist here. The binding agent rules for this branch live in
[`rust/AGENTS.md`](rust/AGENTS.md) — read it (and the skill files it links) before
working on anything under `rust/`.

Every PR must check `README.md` and the [wiki](https://github.com/DemianosHB/neodysk/wiki)
and update the wiki pages the change affects **in the same PR** — this is mandatory
for every PR, not optional; the checklist in
[`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md) enforces this.
All wiki pages live in [`rust/docs/`](rust/docs) in this branch and are published to
the wiki by [`.github/workflows/rust-wiki-sync.yml`](.github/workflows/rust-wiki-sync.yml)
on merge to `rust` — update them by editing the file under `rust/docs/` in the PR,
never directly in the wiki UI.

The public website under [`site/`](site/) must be checked the same way in every PR.
Its `/docs/` pages are generated from `rust/docs/`, so those follow the wiki edits, but
the hand-written pages in `site/src/pages/` (home, how it works, compare, switching,
neodysk vs infinidysk) and its config are not. Check whether the change makes any of
them stale and update them **in the same PR**. Say in the PR body which site pages you
checked, or that none are affected.

Every PR body carries a "Release note (plain language)" section (see
[`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md));
[`.github/workflows/rust-release-notes.yml`](.github/workflows/rust-release-notes.yml)
builds the "Highlights" section of a published GitHub release from these notes, one bullet
per merged PR, for the tag's interval. For purely internal changes write exactly `N/A`
(a leading "N/A" with a trailing explanation is also dropped) or set the
`release-notes: skip` label; anything else is published verbatim as a bullet, so never
start a real user-facing note with "N/A".
