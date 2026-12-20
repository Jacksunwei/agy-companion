---
name: worktree-cargo-clean
description: Audit linked git worktrees for leftover Cargo target/ dirs and reclaim disk space with cargo clean; never cleans the main checkout.
---

# Worktree Cargo Clean

Reclaim disk storage by finding and cleaning leftover Cargo `target/` directories across linked git worktrees.

## Safety Guardrails

- **Never clean the main checkout.** Identify it dynamically as the first `worktree ` entry returned by `git worktree list --porcelain` and always exclude it.
- **Never clean an active worktree.** Skip any worktree with a live `cargo`/`rustc` process, active work in progress, or uncommitted changes unless the user explicitly confirms.
- **Report-First Gate.** Always run the read-only audit and present the table of linked worktrees with `target/` directories first. Wait for user confirmation before running `cargo clean`, unless the user explicitly asked to clean immediately.

## 1. Audit Linked Worktrees (Read-Only)

Run this portable check to inspect all worktrees, their `target/` sizes, last-modified timestamps, dirty file counts, and any active `cargo`/`rustc` processes:

```bash
main_wt=""
git worktree list --porcelain | awk '/^worktree /{sub(/^worktree /,""); print}' | while IFS= read -r wt; do
  if [ -z "$main_wt" ]; then
    main_wt="$wt"
    if [ -d "$wt/target" ]; then
      sz=$(du -sh "$wt/target" 2>/dev/null | awk '{print $1}')
      echo "MAIN_EXCLUDED | $sz | $wt"
    else
      echo "MAIN_EXCLUDED | clean | $wt"
    fi
    continue
  fi

  if [ -d "$wt/target" ]; then
    sz=$(du -sh "$wt/target" 2>/dev/null | awk '{print $1}')
    if stat -f '%m' "$wt/target" >/dev/null 2>&1; then
      last=$(find "$wt/target" -maxdepth 1 -mindepth 1 -exec stat -f '%m' {} + 2>/dev/null | sort -nr | head -1)
      ts=$(date -r "${last:-0}" '+%Y-%m-%d %H:%M' 2>/dev/null || echo "unknown")
    else
      last=$(find "$wt/target" -maxdepth 1 -mindepth 1 -exec stat -c '%Y' {} + 2>/dev/null | sort -nr | head -1)
      ts=$(date -d "@${last:-0}" '+%Y-%m-%d %H:%M' 2>/dev/null || echo "unknown")
    fi
    dirt=$(git -C "$wt" status --porcelain 2>/dev/null | wc -l | tr -d ' ')
    echo "HAS_TARGET | $sz | last_modified=$ts | dirty_files=$dirt | $wt"
  else
    echo "CLEAN | - | $wt"
  fi
done
echo "---running cargo/rustc---"
pgrep -fl 'cargo|rustc' | grep -v pgrep || echo "none"
```

Present the findings concisely:

- A Markdown table of linked worktrees with `target/`, sorted by size descending:
  `| Worktree | target/ size | Last touched | Dirty files |`
- Total reclaimable disk space across those linked worktrees (approximate from `du -sh`).
- The main checkout size noted as intentionally excluded.
- Count and names of already-clean linked worktrees.
- Any running `cargo`/`rustc` processes.

Ask the user to confirm which worktrees to clean before proceeding.

## 2. Clean Approved Worktrees

For each approved linked worktree (never the main checkout), run:

```bash
cargo clean --manifest-path "<wt>/Cargo.toml"
```

Large `target/` directories can take 10–30 seconds each to remove. `cargo clean` prints the exact file count and GiB freed per worktree.

## 3. Verify & Report

After cleaning completes, confirm `[ ! -d "<wt>/target" ]` for each cleaned worktree:

```bash
for wt in <approved-worktree-paths>; do
  if [ -d "$wt/target" ]; then
    echo "STILL PRESENT: $wt/target ($(du -sh "$wt/target" 2>/dev/null | awk '{print $1}'))"
  else
    echo "gone: $wt"
  fi
done
```

Report a summary table of cleaned worktrees with the GiB freed from `cargo clean`, the total GiB freed, and confirmation that the main checkout was left untouched.
