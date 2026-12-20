# Cargo `target/` Cleanup

Reclaim disk storage by removing leftover Cargo `target/` directories from linked git worktrees.

## Safety Rules

- **Never clean the main checkout.** Identify it dynamically as the first `worktree ` entry from `git worktree list --porcelain` and exclude it.
- **Skip active and dirty worktrees.** Exclude any worktree with a live `cargo`/`rustc` process, uncommitted changes (`dirty > 0`), or an unreadable `git status` (`dirty=?`) from Batch A.
- **Deduplicate against Batch B.** If a clean merged worktree is already slated for removal in Batch B, omit it from Batch A's reclaimable total so disk savings are not double-counted.

## 1. Read-Only Audit

Run this portable check (works on macOS and Linux, including GNU coreutils):

```bash
main_wt=""
while IFS= read -r wt; do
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
    ts=$(python3 - "$wt/target" <<'PY'
import datetime, os, sys
target = sys.argv[1]
mtimes = []
try:
    with os.scandir(target) as it:
        for entry in it:
            try:
                mtimes.append(entry.stat(follow_symlinks=False).st_mtime)
            except OSError:
                pass
    if not mtimes:
        mtimes.append(os.stat(target).st_mtime)
    print(datetime.datetime.fromtimestamp(max(mtimes)).strftime("%Y-%m-%d %H:%M"))
except OSError:
    print("unknown")
PY
    )
    if st_out=$(git -C "$wt" status --porcelain 2>/dev/null); then
      if [ -z "$st_out" ]; then
        dirt=0
      else
        dirt=$(printf '%s\n' "$st_out" | wc -l | tr -d ' ')
      fi
    else
      dirt="?"
    fi
    echo "HAS_TARGET | $sz | last_modified=$ts | dirty_files=$dirt | $wt"
  else
    echo "CLEAN | - | $wt"
  fi
done < <(git worktree list --porcelain | awk '/^worktree /{sub(/^worktree /,""); print}')

echo "---running cargo/rustc---"
pids=$(pgrep -x 'cargo|rustc' 2>/dev/null || true)
if [ -n "$pids" ]; then
  ps -o pid=,command= -p "$(printf '%s\n' "$pids" | paste -sd, -)"
else
  echo "none"
fi
```

Include in **Batch A**:

- Table sorted by `target/` size descending: `| Worktree | target/ size | Last touched | Dirty files |`
- Approximate total reclaimable disk space across Batch A worktrees (`du -sh`), excluding main, dirty/error worktrees, and any worktrees already counted in Batch B
- Main checkout size noted as intentionally excluded
- Count and names of already-clean linked worktrees
- Any active `cargo`/`rustc` processes

## 2. Execute (After Batch Approval)

For each approved linked worktree (never the main checkout; unset `CARGO_TARGET_DIR` so cleaning targets `<wt>/target` rather than an external build dir):

```bash
for wt in "/path/to/worktree-one" "/path/to/worktree-two"; do
  env -u CARGO_TARGET_DIR cargo clean --manifest-path "$wt/Cargo.toml"
done
```

Large `target/` directories can take 10–30 seconds each. `cargo clean` reports the exact file count and GiB freed per worktree.

## 3. Verify

```bash
for wt in "/path/to/worktree-one" "/path/to/worktree-two"; do
  if [ -d "$wt/target" ]; then
    echo "STILL PRESENT: $wt/target ($(du -sh "$wt/target" 2>/dev/null | awk '{print $1}'))"
  else
    echo "gone: $wt"
  fi
done
```

Report a summary table of cleaned worktrees, GiB freed from `cargo clean`, total GiB freed, and confirm the main checkout was left untouched.
