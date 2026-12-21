## Summary

<!-- What does this PR change for end users? -->

## Type of change

<!-- Check all that apply -->
- [ ] Bug fix
- [ ] New feature
- [ ] Refactoring / internal change
- [ ] Documentation
- [ ] CI / build / tooling
- [ ] Other

## Testing

<!-- How was this change verified? Name the commands run and any manual steps. -->

## Related issues

<!-- Link related issues here, e.g. Closes #123 -->

## Breaking changes

- [ ] This PR contains breaking changes
<!-- If checked, describe the breaking change and the required migration steps: -->

### Release note (plain language)

<!-- 1–2 sentences a non-technical reader understands; this becomes a bullet in the
     "Highlights" section of the GitHub release (built by rust-release-notes.yml from the
     merged PR bodies). Write "N/A" for purely internal changes (deps, CI, refactoring
     without user impact), or set the `release-notes: skip` label instead. -->

## Checklist

- [ ] Local checks for this change pass (`cargo fmt --all --check` plus the smallest test that exercises the behavior; docs-only PRs skip builds) — state in the PR what passed locally and what is left to CI
- [ ] Commit messages and the PR title follow Conventional Commits (`<type>(<scope>): …`)
- [ ] Release note above is filled in (or `N/A` / `release-notes: skip` for purely internal changes)
- [ ] **Docs checked and updated where needed (required for every PR):** the root `README.md` plus the affected pages of the [wiki](https://github.com/DemianosHB/neodysk/wiki) reflect this change; stale pages are updated in the same PR
- [ ] **Website checked (required for every PR):** the hand-written pages under `site/src/pages/` still match this change; stale ones are updated in the same PR, or the PR body says none are affected
- [ ] No media/release titles and no secrets (provider passwords, API keys, cookies) anywhere in the PR
