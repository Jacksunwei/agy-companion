# Git Worktrees & Branches Cleanup

PRs here are squash-merged, so `git branch --merged` misses them. Match `ahead > 0` branches against `gh pr list` **and** verify `headRefOid` equals the branch tip so reused/fork-colliding names stay safe.

## 1. Audit

```bash
git fetch --prune origin
echo "=== OPEN PRs ==="
gh pr list --state open --limit 50

echo "=== LINKED WORKTREES ==="
cur_wt=$(git rev-parse --show-toplevel 2>/dev/null || true)
main_wt=""
while IFS= read -r wt; do
  if [ -z "$main_wt" ]; then
    main_wt="$wt"; echo "MAIN_EXCLUDED | $wt"; continue
  fi
  is_cwd=0; [ "$wt" = "$cur_wt" ] && is_cwd=1
  branch=$(git -C "$wt" branch --show-current 2>/dev/null || true)
  [ -z "$branch" ] && branch="detached"
  if st=$(git -C "$wt" status --porcelain 2>/dev/null); then
    dirty=$([ -z "$st" ] && echo 0 || printf '%s\n' "$st" | wc -l | tr -d ' ')
  else
    dirty="?"
  fi
  ahead=$(git -C "$wt" rev-list --count "origin/main..HEAD" 2>/dev/null || echo "?")
  echo "WT | cwd=$is_cwd | dirty=$dirty | ahead=$ahead | branch=$branch | $wt"
done < <(git worktree list --porcelain | awk '/^worktree /{sub(/^worktree /,""); print}')

echo "=== DIRECTLY MERGED (-d) ==="
git branch --merged origin/main --format='%(refname:short)' | awk '$0 != "main"'

echo "=== NON-ANCESTOR (PR + SHA) ==="
while IFS= read -r b; do
  [ "$b" = "main" ] && continue
  ahead=$(git rev-list --count "origin/main..$b")
  [ "$ahead" -gt 0 ] || continue
  tip=$(git rev-parse "$b")
  pr=$(gh pr list --state all --head "$b" --json number,state,headRefOid,title \
    --jq ".[] | \"#\(.number) \(.state) sha_match=\(.headRefOid == \"$tip\") \(.title)\"" | head -1)
  echo "$b (ahead=$ahead tip=${tip:0:7}) => ${pr:-NO PR}"
done < <(git for-each-ref --format='%(refname:short)' refs/heads/)

echo "=== REMOTE HEADS ==="
git ls-remote --heads origin
```

Exclude `main`, open-PR branches, `cwd=1`, and `dirty=?` worktrees. Classify the rest per `SKILL.md` (Batch B requires `dirty=0`, `cwd=0`, `branch != detached`, and either `ahead=0` or `MERGED sha_match=true`; everything else goes into D1/D2/D3).

## 2. Clean (after approval)

Remove worktrees *before* deleting their branches. Never run `git worktree remove` from inside `$wt`.

```bash
# Approved Batch B (and any approved D1/D2) worktrees
for wt in "/path/one" "/path/two"; do git worktree remove "$wt"; done
git worktree prune

# Batch B branches
git branch -d <direct-merged>
git branch -D <sha-verified-squash-merged>

# Batch D1/D2 local branches (only if explicitly approved)
git branch -D <approved-d-local>

# Batch D3 remote branches (only if explicitly approved)
git push origin --delete <approved-remote>
git fetch --prune origin
```

## 3. Verify

```bash
git worktree list && git branch -vv && git ls-remote --heads origin
```
