---
name: local-cleanup
description: Daily local dev cleanup: audit Cargo target/ dirs, stale git worktrees, merged branches, and Antigravity Previous Worktrees.
---

# Local Cleanup

Daily local development cleanup across Cargo build artifacts, git worktrees/branches, and Antigravity Desktop's saved **Previous Worktrees** history.

## Cleanup Types & References

Read only the reference(s) matching the requested cleanup (or all three for a full local cleanup):

| Cleanup Type | Scope | Reference |
| --- | --- | --- |
| **Cargo `target/`** | Reclaim build-artifact disk space in linked worktrees | [`references/cargo-target.md`](references/cargo-target.md) |
| **Git worktrees & branches** | Remove clean merged worktrees, merged/squash-merged local branches, and optional stale remote branches | [`references/git-worktrees-and-branches.md`](references/git-worktrees-and-branches.md) |
| **Antigravity Previous Worktrees** | Prune dead `environments.environments` entries from the project JSON | [`references/antigravity-worktrees.md`](references/antigravity-worktrees.md) |

## General Workflow

1. **Read-Only Audit.** Run the audit step in each relevant reference file without mutating disk, git refs, or Antigravity config.
2. **Group into Batches by Type & Risk.** Never ask the user to approve items one by one. Consolidate all findings into clear batches:
   - **Batch A — Cargo `target/` dirs (Safe):** Linked worktrees with leftover `target/` directories (main checkout and active builds excluded).
   - **Batch B — Clean merged worktrees & local branches (Safe):** Clean linked worktrees on merged/squash-merged PRs, plus directly merged (`git branch --merged`) and PR-confirmed squash-merged local branches.
   - **Batch C — Antigravity "Previous Worktrees" history (Safe):** Dead project JSON entries whose `folderUri` no longer exists (including worktrees being removed in Batch B).
   - **Batch D — Unmerged / closed-PR / remote branches (Opt-in / Risky):** Risky local branches and any remote branch deletions; kept separate from safe batches and untouched unless explicitly opted in.
3. **Batched Confirmation Gate.** Present one summary table showing each batch's item count, disk impact, risk level, and notable items (list exact branch/worktree names inside each batch), then request approval per batch (e.g., via `ask_question` multi-select or clear batch choices) before deleting anything.
4. **Execute in Dependency Order & Verify.** Run only approved batches in this order:
   1. `cargo clean` on approved linked worktrees (Batch A)
   2. `git worktree remove` + `git worktree prune` (Batch B — must precede deleting checked-out branches)
   3. `git branch -d` / `-D`, then any approved remote deletions + `git fetch --prune origin` (Batches B & D)
   4. Prune Antigravity project JSON `environments.environments` (Batch C — after worktree removal so newly deleted paths are pruned too)
   Then run each reference's verification step and report a concise before/after summary.

## Hard Safety Guardrails

- **Never clean `target/` in the main checkout** (identified dynamically as the first `worktree ` entry from `git worktree list --porcelain`).
- **Never `rm -rf` a git worktree directly** — always use `git worktree remove` + `git worktree prune` so git metadata stays consistent.
- **Never delete unmerged or remote branches** without explicit opt-in in Batch D.
- **Never save project JSON backups inside `~/.gemini/config/projects/`** (Antigravity's file watcher monitors that directory).
- **Never hardcode usernames, absolute home paths, or project UUIDs** — resolve them dynamically at runtime.
