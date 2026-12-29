# Cargo `target/` Cleanup

Remove leftover `target/` dirs from clean, idle linked worktrees.

## 1. Audit

```bash
main_wt=""
while IFS= read -r wt; do
  if [ -z "$main_wt" ]; then
    main_wt="$wt"; echo "MAIN_EXCLUDED | $wt"; continue
  fi
  [ -d "$wt/target" ] || { echo "CLEAN | - | $wt"; continue; }
  sz=$(du -sh "$wt/target" 2>/dev/null | awk '{print $1}')
  ts=$(python3 -c 'import datetime,os,sys; p=sys.argv[1]; ms=[e.stat(follow_symlinks=False).st_mtime for e in os.scandir(p)]+[os.stat(p).st_mtime]; print(datetime.datetime.fromtimestamp(max(ms)).strftime("%Y-%m-%d %H:%M"))' "$wt/target" 2>/dev/null || echo unknown)
  if st=$(git -C "$wt" status --porcelain 2>/dev/null); then
    dirt=$([ -z "$st" ] && echo 0 || printf '%s\n' "$st" | wc -l | tr -d ' ')
  else
    dirt="?"
  fi
  echo "HAS_TARGET | $sz | last=$ts | dirty=$dirt | $wt"
done < <(git worktree list --porcelain | awk '/^worktree /{sub(/^worktree /,""); print}')

pids=$(pgrep -x 'cargo|rustc' 2>/dev/null || true)
echo "---running cargo/rustc---"
[ -n "$pids" ] && ps -o pid=,command= -p "$(printf '%s\n' "$pids" | paste -sd, -)" || echo "none"
```

Exclude main, live builds, `dirty > 0`, `dirty=?`, and worktrees already slated for Batch B removal. Sort Batch A by size descending and note the clean count.

## 2. Clean (after Batch A approval)

Unset `CARGO_TARGET_DIR` so cleaning targets `<wt>/target`:

```bash
for wt in "/path/one" "/path/two"; do
  env -u CARGO_TARGET_DIR cargo clean --manifest-path "$wt/Cargo.toml" && [ ! -d "$wt/target" ] && echo "cleaned: $wt"
done
```

## 3. Optional: Prune Stale Version Hashes (`cargo-sweep`)

Each `-dev.N` version bump changes workspace crate metadata hashes in `target/debug/{build,incremental}`, and Cargo never deletes superseded hash directories on its own. To prune old hashes in an active checkout (including the main checkout) without wiping warm incremental caches, install `cargo-sweep` and run an age-based sweep:

```bash
cargo install cargo-sweep   # one-time
cargo sweep --time 7        # delete artifacts not touched in 7 days
```
