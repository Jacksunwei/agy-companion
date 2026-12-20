# Antigravity "Previous Worktrees" Cleanup

Prune stale **Previous Worktrees** menu entries from Antigravity Desktop's project config JSON.

## Why Git Cleanup Alone Doesn't Clear the Menu

Antigravity Desktop's **Previous Worktrees** dropdown does not read `git worktree list`. It reads `environments.environments` inside `~/.gemini/config/projects/<project-id>.json`. Removing a worktree with `git worktree remove` leaves its historical entry behind until pruned from that file.

Your conversations and transcript history are **not** deleted — only dead local environment entries (entries with `≥ 1` local `file://` URI whose directories no longer exist) are removed. Remote, SSH, and cloud entries with no local `file://` URI are always kept.

## 1. Read-Only Audit

Dynamically locate project JSON(s) matching the main checkout root (works even when invoked from a linked worktree; never hardcode a project UUID or home path):

```bash
python3 - <<'PY'
from __future__ import annotations

import json, subprocess
from pathlib import Path
from urllib.parse import unquote, urlparse

def main_worktree_root() -> Path:
    out = subprocess.check_output(["git", "worktree", "list", "--porcelain"], text=True)
    for line in out.splitlines():
        if line.startswith("worktree "):
            return Path(line[len("worktree "):]).resolve()
    raise SystemExit("Unable to determine main git worktree")

def uri_to_local_path(uri: str) -> Path | None:
    parsed = urlparse(uri)
    if parsed.scheme != "file" or parsed.netloc not in ("", "localhost"):
        return None
    return Path(unquote(parsed.path)).resolve()

def is_dead_local_env(env: dict) -> bool:
    resources = (env.get("resources") or {}).get("resources") or []
    local_paths = [
        pt for r in resources
        if (pt := uri_to_local_path(r.get("folderUri", ""))) is not None
    ]
    return bool(local_paths) and not any(pt.is_dir() for pt in local_paths)

repo_root = main_worktree_root()
projects_dir = Path.home() / ".gemini/config/projects"

matches = []
for p in sorted(projects_dir.glob("*.json")):
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except Exception:
        continue
    for r in (data.get("projectResources") or {}).get("resources") or []:
        uri = (r.get("gitFolder") or {}).get("folderUri", "")
        if uri_to_local_path(uri) == repo_root:
            matches.append((p, data))
            break

if not matches:
    print(f"No project JSON matched main repo root: {repo_root}")
    raise SystemExit(0)

for p, data in matches:
    envs = (data.get("environments") or {}).get("environments") or []
    missing = [e.get("name", e.get("id", "?")) for e in envs if is_dead_local_env(e)]
    kept = len(envs) - len(missing)
    print(f"PROJECT={data.get('name')} | FILE={p}")
    print(f"  total={len(envs)} keep={kept} missing_local={len(missing)}")
    if missing:
        sample = ", ".join(missing[:10])
        suffix = f" (+{len(missing) - 10} more)" if len(missing) > 10 else ""
        print(f"  missing_sample: {sample}{suffix}")
PY
```

Include in **Batch C**:

- Project name and matched file path(s)
- `total` entries, `keep` (existing local + non-local entries), and `missing_local` stale entries (plus any Batch B worktrees that will become missing after removal)

## 2. Execute (After Batch Approval)

**Run after Batch B worktree removal** so newly removed worktrees are pruned too.

1. **Quit the Antigravity app first** so the running process does not overwrite the edited file. If this session is running inside Antigravity Desktop, finish Batches A, B, and D first and hand the command below to the user to run from an external terminal after quitting Desktop.
2. **Back up outside `~/.gemini/config/projects/`** into a private `0700` temp directory (Antigravity's file watcher monitors `projects/`; never place backups there).
3. **Prune dead local entries atomically** (`os.open` with preserved permissions + `os.replace`, cleaning up `.tmp` on error, and skipping writes when nothing changed):

```bash
python3 - <<'PY'
from __future__ import annotations

import json, os, shutil, subprocess, tempfile
from pathlib import Path
from urllib.parse import unquote, urlparse

def main_worktree_root() -> Path:
    out = subprocess.check_output(["git", "worktree", "list", "--porcelain"], text=True)
    for line in out.splitlines():
        if line.startswith("worktree "):
            return Path(line[len("worktree "):]).resolve()
    raise SystemExit("Unable to determine main git worktree")

def uri_to_local_path(uri: str) -> Path | None:
    parsed = urlparse(uri)
    if parsed.scheme != "file" or parsed.netloc not in ("", "localhost"):
        return None
    return Path(unquote(parsed.path)).resolve()

def is_dead_local_env(env: dict) -> bool:
    resources = (env.get("resources") or {}).get("resources") or []
    local_paths = [
        pt for r in resources
        if (pt := uri_to_local_path(r.get("folderUri", ""))) is not None
    ]
    return bool(local_paths) and not any(pt.is_dir() for pt in local_paths)

repo_root = main_worktree_root()
projects_dir = Path.home() / ".gemini/config/projects"

matches = []
for p in sorted(projects_dir.glob("*.json")):
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except Exception:
        continue
    for r in (data.get("projectResources") or {}).get("resources") or []:
        uri = (r.get("gitFolder") or {}).get("folderUri", "")
        if uri_to_local_path(uri) == repo_root:
            matches.append((p, data))
            break

if not matches:
    raise SystemExit(f"No project JSON matched main repo root: {repo_root}")

backup_dir = None
for p, data in matches:
    envs_obj = data.get("environments")
    if not isinstance(envs_obj, dict) or not isinstance(envs_obj.get("environments"), list):
        print(f"Skipped {p.name}: no environments list")
        continue

    envs = envs_obj["environments"]
    kept = [e for e in envs if not is_dead_local_env(e)]
    if len(kept) == len(envs):
        print(f"Unchanged {p.name}: {len(envs)} environments")
        continue

    if backup_dir is None:
        backup_dir = Path(tempfile.mkdtemp(prefix=f"{repo_root.name}-backup-"))
    backup = backup_dir / p.name
    shutil.copy2(p, backup)

    envs_obj["environments"] = kept
    payload = (json.dumps(data, indent=2) + "\n").encode("utf-8")
    mode = p.stat().st_mode & 0o777
    tmp = p.with_suffix(".json.tmp")
    try:
        fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, mode)
        with os.fdopen(fd, "wb") as f:
            f.write(payload)
        os.replace(tmp, p)
    except Exception:
        tmp.unlink(missing_ok=True)
        raise
    print(f"Pruned {p.name}: {len(envs)} -> {len(kept)} environments (backup: {backup})")
PY
```

4. **Reopen Antigravity** and confirm the **Previous Worktrees** dropdown only lists active worktrees.

## 3. Verify

Confirm valid `before -> after` counts, backup file(s) exist (when any file changed), and each target JSON parses cleanly:

```bash
python3 -c 'import json, sys
with open(sys.argv[1], encoding="utf-8") as f:
    d = json.load(f)
print(len((d.get("environments") or {}).get("environments") or []), "entries")' "<matched-project-json>"
```
