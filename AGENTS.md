# AGENTS.md

This branch (`rust`) contains only the Rust port under [`rust/`](rust/); the C# 1.x
tree does not exist here. The binding agent rules for this branch live in
[`rust/AGENTS.md`](rust/AGENTS.md) — read it (and the skill files it links) before
working on anything under `rust/`.

Every PR must check `README.md` and the [wiki](https://github.com/DemianosHB/neodysk/wiki)
and update the wiki pages the change affects **in the same PR** — this is mandatory
for every PR, not optional; the checklist in
[`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md) enforces this.
Wiki pages that are synced from `rust/docs/` (see
`.github/workflows/rust-wiki-sync.yml`) are updated by editing the source file under
`rust/docs/` in the PR; the sync publishes them to the wiki on merge to `rust`.
Hand-written wiki pages are edited directly in the wiki.
