# Git Worktrees & Branches Cleanup

Remove clean merged linked worktrees, directly merged and SHA-verified squash-merged local branches, and (only if explicitly opted in) Batch D items.

## Why `git branch --merged` Alone Isn't Enough

This repo squash-merges PRs, which creates a new commit hash on `main`. `git branch --merged origin/main` therefore misses squash-merged branches. Always cross-check `ahead > 0` branches against PR history (`gh pr list`) **including `headRefOid`** so reused or fork-colliding branch names are never mistaken for merged work.

## 1. Read-Only Audit

`git fetch --prune origin` refreshes remote-tracking refs (`refs/remotes/origin/*`) only; it does not touch local branches or working trees.

```bash
git fetch --prune origin
echo "=== OPEN PRs ==="
gh pr list --state open --limit 50

echo "=== LINKED WORKTREES ==="
cur_wt=$(git rev-parse --show-toplevel 2>/dev/null || true)
main_wt=""
while IFS= read -r wt; do
  if [ -z "$main_wt" ]; then
    main_wt="$wt"
    echo "MAIN_EXCLUDED | $wt"
    continue
  fi
  is_cwd=0
  [ "$wt" = "$cur_wt" ] && is_cwd=1
  branch=$(git -C "$wt" branch --show-current 2>/dev/null || true)
  [ -z "$branch" ] && branch="detached"
  if st_out=$(git -C "$wt" status --porcelain 2>/dev/null); then
    if [ -z "$st_out" ]; then
      dirty=0
    else
      dirty=$(printf '%s\n' "$st_out" | wc -l | tr -d ' ')
    fi
  else
    dirty="?"
  fi
  ahead=$(git -C "$wt" rev-list --count "origin/main..HEAD" 2>/dev/null || echo "?")
  echo "WT | cwd=$is_cwd | dirty=$dirty | ahead=$ahead | branch=$branch | $wt"
done < <(git worktree list --porcelain | awk '/^worktree /{sub(/^worktree /,""); print}')

echo "=== DIRECTLY MERGED LOCAL BRANCHES (safe -d) ==="
while IFS= read -r b; do
  [ "$b" = "main" ] && continue
  echo "$b"
done < <(git branch --merged origin/main --format='%(refname:short)')

echo "=== NON-ANCESTOR LOCAL BRANCHES (SHA-verified against PRs) ==="
while IFS= read -r b; do
  [ "$b" = "main" ] && continue
  ahead=$(git rev-list --count "origin/main..$b")
  if [ "$ahead" -gt 0 ]; then
    tip=$(git rev-parse "$b")
    pr_info=$(gh pr list --state all --head "$b" --json number,state,headRefOid,title \
      --jq ".[] | \"#\(.number) \(.state) sha_match=\(.headRefOid == \"$tip\") \(.title)\"" | head -1)
    echo "$b (ahead=$ahead tip=${tip:0:7}) => ${pr_info:-NO PR}"
  fi
done < <(git for-each-ref --format='%(refname:short)' refs/heads/)

echo "=== REMOTE HEADS ==="
git ls-remote --heads origin
```

Classify findings into batches:

- **Batch B (Safe):**
  - Clean linked worktrees (`cwd=0`, `dirty=0`, `branch != detached`) whose branch is directly merged (`ahead=0`) or has `MERGED sha_match=true`.
  - Directly merged local branches (`git branch --merged origin/main`, excluding `main`).
  - `ahead > 0` local branches confirmed `MERGED sha_match=true` in GitHub PR history.
- **Batch D (Opt-in / Risky — sub-group independently):**
  - **D1:** Closed-not-merged PR local branches (note if a superseding PR merged into `main`) and any clean worktrees checked out on them.
  - **D2:** No-PR branches, `sha_match=false` branches (`git diff --stat origin/main...<branch>`), detached-HEAD worktrees, and dirty/unreadable worktrees (`dirty > 0` or `dirty=?`).
  - **D3:** Stale remote branches on `origin`.
- **Exclude:** `main`, any branch with an open PR, and the current session's `cwd=1` worktree (or `cd` to the main checkout first).

## 2. Execute (After Batch Approval)

**Dependency order matters:** remove linked worktrees *before* deleting their checked-out branches, and never run `git worktree remove` from inside `$wt`.

```bash
# 1. Remove approved clean Batch B worktrees (never rm -rf directly)
#    Optional: `env -u CARGO_TARGET_DIR cargo clean --manifest-path "$wt/Cargo.toml" 2>/dev/null || true`
#    (redundant if Batch A already ran; `git worktree remove` deletes the directory either way)
for wt in "/path/to/worktree-one" "/path/to/worktree-two"; do
  git worktree remove "$wt"
done
git worktree prune

# 2. Delete directly merged local branches (Batch B)
git branch -d <directly-merged-branches>

# 3. Delete SHA-verified squash-merged local branches (Batch B)
git branch -D <squash-merged-branches>

# 4a. ONLY if Batch D1/D2 local cleanup was explicitly approved
for wt in "/path/to/approved-batch-d-worktree"; do
  git worktree remove "$wt"
done
git worktree prune
git branch -D <approved-batch-d-local-branches>

# 4b. ONLY if Batch D3 remote cleanup was explicitly approved
git push origin --delete <approved-remote-branches>
git fetch --prune origin
```

## 3. Verify

```bash
git worktree list
git branch -vv
git ls-remote --heads origin
```

Report counts removed per category (worktrees, `-d` branches, `-D` squash-merged branches, and any D1/D2/D3 items) and list what was intentionally kept.
