---
name: local-cleanup
description: Daily local cleanup: Cargo target/ dirs, stale worktrees, merged branches, Antigravity Previous Worktrees. Not for repo-hygiene or local-dev.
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

1. **Read-Only Audit.** Run the audit step in each relevant reference file. `git fetch --prune origin` is permitted to refresh remote-tracking refs while leaving local branches, working trees, and Antigravity config untouched.
2. **Group into Batches by Type & Risk.** Never ask the user to approve items one by one. Consolidate findings from safest to riskiest:
   - **Batch A — Cargo `target/` dirs (Safe):** Linked worktrees with leftover `target/` directories, excluding the main checkout, active builds, and dirty/unreadable worktrees (`dirty > 0` or `dirty=?`). Deduplicate any worktree already slated for Batch B removal from Batch A's reclaimable total so disk savings are not double-counted.
   - **Batch B — Clean merged worktrees & local branches (Safe):** Clean (`dirty=0`) linked worktrees (excluding the main checkout and the current session's `cwd` worktree) on directly merged (`ahead=0`) or SHA-verified `MERGED` PR branches, plus directly merged and SHA-verified squash-merged local branches.
   - **Batch C — Antigravity "Previous Worktrees" history (Safe):** Dead project JSON entries that have `≥ 1` local `file://` URI whose directories no longer exist (including Batch B worktrees after removal). Requires quitting and reopening Antigravity Desktop.
   - **Batch D — Unmerged / closed-PR / remote / dirty items (Opt-in / Risky):** Sub-grouped so each tier can be approved independently:
     - **D1:** Closed-not-merged PR local branches (and clean worktrees on them)
     - **D2:** No-PR / SHA-mismatched / detached-HEAD / dirty-worktree items
     - **D3:** Remote `origin` branch deletions
3. **Batched Confirmation Gate.** Omit empty batches; if nothing needs cleanup, report clean and skip the gate. Otherwise present one summary table (count, disk impact, risk level per batch), listing full exact names for Batches A, B, and D, and exact count plus up to a 10-item sample for Batch C (or the full list when `<= 10`).
   - Request approval per batch (and per D1/D2/D3 sub-group or item when Batch D is present) using `ask_question`, or in prose if unavailable (e.g., `"reply with batch letters: A, B, C, or specific D items"`).
   - If Batch C is approved while running inside Antigravity Desktop, note that quitting Desktop kills the active session — finish Batches A, B, and D first, then hand the user the Batch C prune command to run from an external terminal after quitting Desktop.
4. **Execute in Dependency Order & Verify.** Run only approved batches in this order:
   1. **Batch A:** `env -u CARGO_TARGET_DIR cargo clean` on approved linked worktrees (skip any already slated for Batch B removal).
   2. **Batch B (+ approved Batch D worktrees):** `git worktree remove` + `git worktree prune` before deleting checked-out branches.
   3. **Batches B & D branches:** `git branch -d` (direct merges), `git branch -D` (SHA-verified squash-merged and approved D1/D2 local branches), then approved D3 remote deletions (`git push origin --delete`) + `git fetch --prune origin`.
   4. **Batch C:** Prune Antigravity project JSON after worktree removal (directly if running outside Desktop, or via the handed-off command from an external terminal after quitting Desktop).
   Then run each reference's verification step and report a concise before/after summary.

## Hard Safety Guardrails

- **Never clean `target/` in the main checkout** (identified dynamically as the first `worktree ` entry from `git worktree list --porcelain`).
- **Never `rm -rf` a git worktree directly** — always use `git worktree remove` + `git worktree prune` so git metadata stays consistent.
- **Never remove the current session's `cwd` worktree** or any worktree whose `git status` fails (`dirty=?`).
- **Never delete unmerged, detached-HEAD, or remote branches** without explicit opt-in in Batch D.
- **Never save project JSON backups inside `~/.gemini/config/projects/`** (Antigravity's file watcher monitors that directory).
- **Never hardcode usernames, absolute home paths, or project UUIDs** — resolve them dynamically at runtime.
