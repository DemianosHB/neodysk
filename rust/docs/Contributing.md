# Contributing

PRs target the **`rust`** branch (the 1.x line is archived as `v1-archive`). Read [`rust/AGENTS.md`](https://github.com/DemianosHB/neodysk/blob/rust/rust/AGENTS.md) first — it is binding for humans and AI agents alike.

## PR rules

- **Conventional Commits** for commits and the PR title: `<type>(<scope>): <short imperative description>`. The PR title describes the change for end users; commit messages carry the technical detail. When a PR has a single commit, use the PR title as its subject and put the detail in the body: a squash merge keeps both subjects, and release-please lists the change twice when they differ. Docs/CI/tooling work is `chore(<scope>)`, never bare `docs`/`ci`/`test`. Breaking changes use `!`. Never edit `CHANGELOG.md` by hand.
- **Plain-language release note:** fill the `Release note (plain language)` section of the PR template for every user-facing change — 1–2 sentences a non-technical reader understands. `rust-release-notes.yml` turns the merged PRs' notes into the "Highlights" section of the GitHub release; the release-please changelog stays the technical record. Purely internal changes (deps, CI, refactoring without user impact) write `N/A` there or carry the `release-notes: skip` label.
- Run the local checks for your change (`cargo fmt --all --check` plus the smallest test that exercises the behavior; skip builds for docs-only changes) and state in the PR what passed locally and what is left to CI.
- **Every PR must check the documentation and update the affected pages in the same PR:** the root [`README.md`](https://github.com/DemianosHB/neodysk/blob/rust/README.md) (the only product README; `rust/README.md` only points to it) **and the wiki pages affected by the change**. This applies to every PR — including code-only PRs that change user-facing behavior, settings, routes, config keys or images. The checklist in [`.github/PULL_REQUEST_TEMPLATE.md`](https://github.com/DemianosHB/neodysk/blob/rust/.github/PULL_REQUEST_TEMPLATE.md) enforces this item. Wiki pages live in [`rust/docs/`](https://github.com/DemianosHB/neodysk/tree/rust/rust/docs) in this branch and are published to [the wiki](https://github.com/DemianosHB/neodysk/wiki) by `rust-wiki-sync.yml` on merge — edit the file under `rust/docs/` in the PR, never the wiki UI directly. The *Docs link check* workflow (`rust-docs-links.yml`) fails a PR with a broken wiki or README link; run `python3 .github/scripts/check-doc-links.py` locally first. The same files also build the documentation section of the website [neodysk.stream](https://neodysk.stream) (project in [`site/`](https://github.com/DemianosHB/neodysk/tree/rust/site), workflow `site.yml`); to preview a change, run `cd site && npm ci && npm run dev`, and before pushing `npm test && npm run build && npm run check`.
- Never write media/release titles anywhere (commits, PRs, issues, code, tests, docs, logs): redact as `<release-name>`.
- Never post provider passwords or API keys in issues, PRs or logs.
- Agents never merge PRs; opening the PR and reporting its URL ends the handoff. Never force-push shared branches.

## Translate the UI

The web UI ships English (the source catalog), German and French; server-written text stays English. To contribute or extend a translation:

- Copy `rust/ui/src/locales/en/translation.json` to `rust/ui/src/locales/<tag>/translation.json` (`<tag>` is a BCP 47 language tag, e.g. `es`) and translate the values. Keep the keys exactly as they are, keep every placeholder (`{{name}}`, `{{count, number}}`) and every plural form (`_one`, `_other`, …) with its placeholder, and sort the keys like the English catalog.
- Never translate the product name, setting keys, technical values (paths, hosts, IDs) or the text the server writes; those stay English by design (see `DESIGN.md` › Translations).
- Run `npm run i18n:status` in `rust/ui`: it prints per-language coverage and the missing keys. A language below 100 % falls back to English per key, so a partial catalog is fine to merge — below 90 % coverage it does not appear in the language picker at all (the build computes the same numbers).
- Add `{ tag, name }` to `languages` in `rust/ui/src/i18n.ts` (the name in the language itself, e.g. `Español`) and add a fluent reviewer for the language's folder to `.github/CODEOWNERS`. A machine-assisted draft is welcome only when the PR says so and asks a fluent reviewer to check it.
- `npm run i18n` checks the English catalog only. A feature PR that changes text on an already translated screen also updates the German and French catalogs; any other language follows in its own translation PR.

## Reporting bugs

Open an issue at [DemianosHB/neodysk/issues](https://github.com/DemianosHB/neodysk/issues) — see [Troubleshooting](Troubleshooting) for what to include (image tag, support pack, read trace for playback problems).

## Legal

By contributing you agree the project may use your contribution under the MIT license, and you confirm you have the rights to what you submit. See [Security and responsible use](Security-and-Responsible-Use).