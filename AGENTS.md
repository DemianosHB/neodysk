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
