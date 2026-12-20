---
name: local-cleanup
description: Daily local cleanup: Cargo target/ dirs, stale worktrees, merged branches, Antigravity Previous Worktrees. Not for repo-hygiene or local-dev.
---

# Local Cleanup

Clean up local Cargo `target/` artifacts, git worktrees/branches, and stale Antigravity Desktop **Previous Worktrees** entries. Read only the reference(s) you need.

## Batches (Safe → Risky)

| Batch | Risk | Scope | Reference |
| --- | --- | --- | --- |
| **A** | Safe | Cargo `target/` in clean, idle linked worktrees | [`references/cargo-target.md`](references/cargo-target.md) |
| **B** | Safe | Clean linked worktrees (not main or `cwd`) on merged or SHA-verified `MERGED` PR branches, plus merged local branches | [`references/git-worktrees-and-branches.md`](references/git-worktrees-and-branches.md) |
| **C** | Safe | Dead Antigravity **Previous Worktrees** entries (local dirs missing; requires quitting Desktop) | [`references/antigravity-worktrees.md`](references/antigravity-worktrees.md) |
| **D** | Opt-in | **D1:** closed-PR local branches (+ clean worktrees) · **D2:** no-PR, SHA-mismatch, detached-HEAD, dirty · **D3:** remote `origin` branches | [`references/git-worktrees-and-branches.md`](references/git-worktrees-and-branches.md) |

## Workflow

1. **Audit (read-only).** Run each relevant reference's audit. `git fetch --prune origin` is allowed (remote-tracking refs only).
2. **Group.** Deduplicate Batch B worktrees out of Batch A's disk total. Omit empty batches.
3. **Confirm (batched).** If nothing to clean, report clean and stop. Otherwise show one table (count, disk impact, risk), exact names for A/B/D, and count + ≤10-item sample for C. Ask per batch (and per D1/D2/D3 sub-group or item) via `ask_question`, or in prose if unavailable. If C is approved inside Antigravity Desktop, finish A/B/D first and hand the user the C command to run externally after quitting Desktop.
4. **Execute in order & verify.** Run only approved batches: **A** `cargo clean` → **B/D** `git worktree remove` + `prune` → **B/D** `git branch -d/-D` → **D3** `git push origin --delete` → **C** prune JSON. Run each reference's verify check and report before/after totals.

## Guardrails

- Never clean `target/` in the main checkout (first `worktree ` line of `git worktree list --porcelain`).
- Never `rm -rf` a git worktree; always use `git worktree remove` + `prune`.
- Never remove the session's `cwd` worktree or any worktree with `dirty=?`.
- Never delete unmerged, detached-HEAD, or remote branches without Batch D opt-in.
- Never back up project JSONs inside `~/.gemini/config/projects/`, and never hardcode usernames, home paths, or project UUIDs.
