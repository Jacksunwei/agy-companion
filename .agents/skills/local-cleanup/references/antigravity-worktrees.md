# Antigravity "Previous Worktrees" Cleanup

Prune stale **Previous Worktrees** menu entries from Antigravity Desktop's project config JSON.

## Why Git Cleanup Alone Doesn't Clear the Menu

Antigravity Desktop's **Previous Worktrees** dropdown does not read `git worktree list`. It reads `environments.environments` inside `~/.gemini/config/projects/<project-id>.json`. Removing a worktree with `git worktree remove` leaves its historical entry behind until pruned from that file.

Your conversations and transcript history are **not** deleted — only dead environment entries pointing to missing folders are removed.

## 1. Read-Only Audit

Dynamically locate the project JSON matching the current repo root (never hardcode a project UUID or home path):

```bash
python3 - <<'PY'
import json, subprocess
from pathlib import Path
from urllib.parse import unquote, urlparse

repo_root = Path(
    subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip()
).resolve()
projects_dir = Path.home() / ".gemini/config/projects"

def uri_to_path(uri: str) -> Path | None:
    if not uri.startswith("file://"):
        return None
    return Path(unquote(urlparse(uri).path)).resolve()

matches = []
for p in sorted(projects_dir.glob("*.json")):
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except Exception:
        continue
    for r in data.get("projectResources", {}).get("resources", []):
        uri = r.get("gitFolder", {}).get("folderUri", "")
        if uri_to_path(uri) == repo_root:
            matches.append((p, data))
            break

if not matches:
    print(f"No project JSON matched repo root: {repo_root}")
    raise SystemExit(0)

for p, data in matches:
    envs = data.get("environments", {}).get("environments", [])
    existing, missing = 0, []
    for env in envs:
        uris = [r.get("folderUri", "") for r in env.get("resources", {}).get("resources", [])]
        paths = [uri_to_path(u) for u in uris if u.startswith("file://")]
        if paths and any(pt and pt.is_dir() for pt in paths):
            existing += 1
        else:
            missing.append(env.get("name", env.get("id", "?")))
    print(f"PROJECT={data.get('name')} | FILE={p}")
    print(f"  total={len(envs)} existing={existing} missing={len(missing)}")
    if missing:
        sample = ", ".join(missing[:10])
        suffix = f" (+{len(missing) - 10} more)" if len(missing) > 10 else ""
        print(f"  missing_sample: {sample}{suffix}")
PY
```

Include in **Batch C**:

- Project name and matched file path
- `total` entries, `existing` folders on disk, and `missing` stale entries (plus any Batch B worktrees that will become missing after removal)

## 2. Execute (After Batch Approval)

1. **Ask the user to quit the Antigravity app** first so the running process does not overwrite the edited file.
2. **Back up outside `~/.gemini/config/projects/`** (Antigravity's file watcher monitors that directory; never leave a `.bak` or copy inside it).
3. **Prune dead entries atomically** (`tmp` file + `os.replace`):

```bash
python3 - <<'PY'
import json, os, shutil, subprocess
from pathlib import Path
from urllib.parse import unquote, urlparse

repo_root = Path(
    subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip()
).resolve()
projects_dir = Path.home() / ".gemini/config/projects"

def uri_to_path(uri: str) -> Path | None:
    if not uri.startswith("file://"):
        return None
    return Path(unquote(urlparse(uri).path)).resolve()

def env_exists(env: dict) -> bool:
    for r in env.get("resources", {}).get("resources", []):
        pt = uri_to_path(r.get("folderUri", ""))
        if pt and pt.is_dir():
            return True
    return False

target = None
for p in sorted(projects_dir.glob("*.json")):
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except Exception:
        continue
    for r in data.get("projectResources", {}).get("resources", []):
        if uri_to_path(r.get("gitFolder", {}).get("folderUri", "")) == repo_root:
            target = (p, data)
            break
    if target:
        break

if not target:
    raise SystemExit(f"No project JSON matched repo root: {repo_root}")

p, data = target
backup = Path("/tmp") / f"{repo_root.name}-project-backup.json"
shutil.copy2(p, backup)

envs = data.get("environments", {}).get("environments", [])
kept = [e for e in envs if env_exists(e)]
data["environments"]["environments"] = kept

tmp = p.with_suffix(".json.tmp")
tmp.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
os.chmod(tmp, p.stat().st_mode & 0o777)
os.replace(tmp, p)
print(f"Pruned {p.name}: {len(envs)} -> {len(kept)} environments (backup: {backup})")
PY
```

4. **Ask the user to reopen Antigravity** and confirm the **Previous Worktrees** dropdown only lists active worktrees.

## 3. Verify

Confirm the script printed valid `before -> after` counts, the backup file exists at `/tmp/<repo>-project-backup.json`, and the target JSON parses cleanly:

```bash
python3 -c 'import json, sys; d=json.load(open(sys.argv[1])); print(len(d["environments"]["environments"]), "entries")' "<matched-project-json>"
```
