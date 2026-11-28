## Summary

<!-- Why does this change exist and what does it accomplish? -->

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
- [ ] Design / ADR docs updated in `docs/` if architecture or behavior changed
- [ ] For UI changes: standalone Before / After PR comment with synthetic-data screenshots highlighting changed regions posted (`scripts/pr_screenshots.py`)
- [ ] No secrets, `.env` files, or local/runtime artifacts tracked
