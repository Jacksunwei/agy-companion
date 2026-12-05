## Summary

<!-- 1–2 sentences on the user-visible problem and outcome first, then high-level approach and short scannable bullets. Avoid narrating the diff or dumping file paths/regexes/internal symbols. -->

-

## Verification Evidence

- [ ] `./scripts/agent_check.sh` passed
- [ ] Relevant test suite passed (if applicable)

```text
# Paste verification command summary here
```

## Checklist

- [ ] Branch created from `main` (not pushed directly to `main`)
- [ ] Version bumped across manifests (`python3 -B scripts/bump_version.py`, or `--release` for release-prep PRs)
- [ ] Conventional commit messages answering *why* with zero AI attribution
- [ ] Canonical docs (`docs/design/`, `docs/README.md`, `crates/*/README.md`) updated on boundary changes, and any implemented `docs/proposals/` spec graduated & `git rm`'d on its final PR slice
- [ ] For UI changes: standalone Before / After PR comment with synthetic-data screenshots highlighting changed regions posted (`scripts/pr_screenshots.py`)
- [ ] No secrets, `.env` files, or local/runtime artifacts tracked
