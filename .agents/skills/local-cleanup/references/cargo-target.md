# Cargo `target/` Cleanup

Reclaim disk storage by removing leftover Cargo `target/` directories from linked git worktrees.

## Safety Rules

- **Never clean the main checkout.** Identify it dynamically as the first `worktree ` entry from `git worktree list --porcelain` and exclude it.
- **Skip active worktrees.** Do not clean any worktree with a live `cargo`/`rustc` process or uncommitted changes unless explicitly confirmed.

## 1. Read-Only Audit

Run this portable check (works on macOS BSD and Linux GNU `stat`/`date`):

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

Include in **Batch A**:

- Table sorted by `target/` size descending: `| Worktree | target/ size | Last touched | Dirty files |`
- Approximate total reclaimable disk space across linked worktrees (`du -sh`)
- Main checkout size noted as intentionally excluded
- Count and names of already-clean linked worktrees
- Any active `cargo`/`rustc` processes

## 2. Execute (After Batch Approval)

For each approved linked worktree (never the main checkout):

```bash
cargo clean --manifest-path "<wt>/Cargo.toml"
```

Large `target/` directories can take 10–30 seconds each. `cargo clean` reports the exact file count and GiB freed per worktree.

## 3. Verify

```bash
for wt in <approved-worktree-paths>; do
  if [ -d "$wt/target" ]; then
    echo "STILL PRESENT: $wt/target ($(du -sh "$wt/target" 2>/dev/null | awk '{print $1}'))"
  else
    echo "gone: $wt"
  fi
done
```

Report a summary table of cleaned worktrees, GiB freed from `cargo clean`, total GiB freed, and confirm the main checkout was left untouched.
