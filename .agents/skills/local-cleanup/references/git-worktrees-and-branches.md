# Git Worktrees & Branches Cleanup

Remove clean merged linked worktrees, directly merged and squash-merged local branches, and (only if explicitly opted in) stale remote branches.

## Why `git branch --merged` Alone Isn't Enough

This repo squash-merges PRs, which creates a new commit hash on `main`. `git branch --merged origin/main` therefore misses squash-merged branches. Always cross-check `ahead > 0` branches against PR history (`gh pr list`) before classifying them.

## 1. Read-Only Audit

```bash
git fetch --prune origin
echo "=== OPEN PRs ==="
gh pr list --state open --limit 50

echo "=== LINKED WORKTREES ==="
main_wt=""
git worktree list --porcelain | awk '/^worktree /{sub(/^worktree /,""); print}' | while IFS= read -r wt; do
  if [ -z "$main_wt" ]; then
    main_wt="$wt"
    echo "MAIN_EXCLUDED | $wt"
    continue
  fi
  branch=$(git -C "$wt" branch --show-current 2>/dev/null || echo "detached")
  dirty=$(git -C "$wt" status --porcelain 2>/dev/null | wc -l | tr -d ' ')
  ahead=$(git rev-list --count "origin/main..$branch" 2>/dev/null || echo "?")
  echo "WT | dirty=$dirty | ahead=$ahead | branch=$branch | $wt"
done

echo "=== DIRECTLY MERGED LOCAL BRANCHES (safe -d) ==="
git branch --merged origin/main --format='%(refname:short)' | grep -v '^main$' || true

echo "=== NON-ANCESTOR LOCAL BRANCHES (match against PRs) ==="
for b in $(git for-each-ref --format='%(refname:short)' refs/heads/ | grep -v '^main$'); do
  ahead=$(git rev-list --count "origin/main..$b")
  if [ "$ahead" -gt 0 ]; then
    pr=$(gh pr list --state all --head "$b" --json number,state,title --jq '.[] | "#\(.number) \(.state) \(.title)"' 2>/dev/null | head -1)
    echo "$b (ahead=$ahead) => ${pr:-NO PR}"
  fi
done

echo "=== REMOTE HEADS ==="
git ls-remote --heads origin
```

Classify findings into batches:

- **Batch B (Safe):**
  - Clean linked worktrees (`dirty=0`) whose branch is directly merged (`ahead=0`) or maps to a `MERGED` PR.
  - Directly merged local branches (`git branch --merged origin/main`, excluding `main`).
  - `ahead > 0` local branches confirmed `MERGED` in GitHub PR history.
- **Batch D (Opt-in / Risky — keep separate):**
  - Closed-not-merged PR branches (note whether a superseding PR merged into `main`).
  - No-PR branches with unmerged commits (`git diff --stat origin/main...<branch>`).
  - Any stale remote branches on `origin`.
- **Exclude:** `main`, any branch with an open PR, and any dirty worktree (`dirty > 0`).

## 2. Execute (After Batch Approval)

**Dependency order matters:** remove linked worktrees *before* deleting their checked-out branches.

```bash
# 1. Remove approved clean worktrees (never rm -rf directly)
for wt in <approved-clean-worktrees>; do
  cargo clean --manifest-path "$wt/Cargo.toml" 2>/dev/null || true
  git worktree remove "$wt"
done
git worktree prune

# 2. Delete directly merged local branches
git branch -d <directly-merged-branches>

# 3. Delete PR-confirmed squash-merged local branches
git branch -D <squash-merged-branches>

# 4. ONLY if Batch D remote cleanup was explicitly approved
git push origin --delete <approved-remote-branches>
git branch -D <approved-batch-d-local-branches>
git fetch --prune origin
```

## 3. Verify

```bash
git worktree list
git branch -vv
git ls-remote --heads origin
```

Report counts removed per category (worktrees, `-d` branches, `-D` squash-merged branches, any Batch D branches) and list what was intentionally kept.
