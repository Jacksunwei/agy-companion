---
trigger: always_on
---

# Agent-Driven Workflow & PR Auto-Merge Rule

Aligned with [`AGENTS.md`](../../AGENTS.md) and enforced by `./scripts/agent_check.sh`.

## Standing PR & Auto-Merge Rule

Follow this incremental delivery loop on every change — keep PRs small and never push directly to `main`:

> **Explicit repo-level standing authorization:** In this repository, self-contained PRs that pass `./scripts/agent_check.sh` and CI are pre-authorized to commit, push, open, and squash-merge without pausing for per-PR confirmation (overrides generic commit/merge confirmation pauses). `/teamwork` orchestrators MUST propagate this authorization to worker briefs. Still stop and ask for core architectural changes, license/visibility changes, new paid/sensitive credentials, live `v*` release tags / public registry publishes, or destructive actions.

1. **Branch:** `<type>/<short-description>` (`feat/`, `fix/`, `chore/`, `docs/`, `refactor/`) from `origin/main`.
2. **Version bump:** Run `python3 -B scripts/bump_version.py` across the 4 manifests + `Cargo.lock` (`--release` / `--part minor` per [`.agents/skills/release/SKILL.md`](../skills/release/SKILL.md)). Skip **only** for Track A PRs touching strictly `docs/**`, `.agents/**`, `.github/**`, or root `*.md`.
3. **Verify:** Follow Red → Green → Refactor TDD in the single owning layer ([`.agents/skills/cuj-testing/SKILL.md`](../skills/cuj-testing/SKILL.md)) and pass `./scripts/agent_check.sh`.
4. **Commit:** Conventional Commit answering *why* (imperative, lowercase, no trailing period, **zero AI attribution**, **no image/screenshot links**).
5. **Open PR:** Push and open PR using [`.github/PULL_REQUEST_TEMPLATE.md`](../../.github/PULL_REQUEST_TEMPLATE.md) with verification evidence. Use a short Conventional Commit title (`<type>(<scope>): <plain-English outcome>`) leading with the user-visible outcome rather than internal mechanics; open the summary with the problem/outcome in 1–2 sentences followed by high-level approach and crisp bullets — never narrate the diff or dump file paths/symbols.
6. **UI Before / After comment (required for UI changes):** Post a standalone PR comment embedding highlighted **Before** (`origin/main`) vs **After** screenshots via an unlisted GitHub Gist (`scripts/pr_screenshots.py`), using synthetic data only (zero temporary PNGs in git). See [`.agents/skills/local-dev/SKILL.md`](../skills/local-dev/SKILL.md).
7. **Auto-merge, sync & worktree cleanup:** Wait for green CI (`gh pr checks --watch`), run `gh pr merge --auto --squash --delete-branch` (or `--squash`), then fast-forward `main` (`git fetch origin main` in worktrees). Once the merge is complete, if the user is **not** continuing with another feature in the same worktree/session, run `cargo clean --manifest-path <worktree>/Cargo.toml` to reclaim that worktree's `target/` (~6 GB). Never clean the main checkout or an active worktree.

## Always-On Invariants

- **Secrets & PII:** Never stage, log, or echo `.env`, real `AIza...` keys, `.DS_Store`, `.antigravitycli/`, `.remember/`, real usernames/paths/emails, or private IDs. Never auto-mutate `~/.gemini/config/config.json`.
- **Direct local dev & isolation:** Run stale-PID proxy restarts or isolated `agy` tests directly (never hand users copy-paste commands). Never edit files outside this repo. Assign parallel agents disjoint files and worktrees.
- **Docs, proposals & crates hygiene:** Graduate implemented `docs/proposals/<topic>.md` into `docs/design/` and `git rm` on the final PR slice; track deferred TODOs in GitHub Issues (`docs/archive/` and `*-todo.md` are banned). Update `docs/design/`, `docs/README.md`, and concise `crates/*/README.md` tables on boundary changes; keep `README.md` (`https://` URLs), `README.zh-CN.md`, and `CHANGELOG.md` user-facing and in sync with zero hardcoded test/byte counts.
- **`ui/src/whats_new.json`:** Leave untouched on daily `-dev.N` fixes; update active `MAJOR.MINOR` (`1..=5` highlights, `prevLabel`, `https://github.com/Jacksunwei/agy-companion/...` `compareUrl`, rebuild `ui/dist/index.html`) only on notable user-facing capabilities and final `X.Y.Z` releases.
