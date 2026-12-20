# Antigravity "Previous Worktrees" Cleanup

The **Previous Worktrees** dropdown reads `environments.environments` in `~/.gemini/config/projects/<project-id>.json`, not `git worktree list`. Pruning removes only dead local entries (`≥1` local `file://` URI, dir missing); remote/SSH/cloud entries and conversations stay untouched.

## 1. Audit (dry-run) / 2. Prune (`--apply`)

Run dry-run first. Quit Antigravity Desktop before `--apply` so it does not overwrite the JSON.

```bash
python3 - <<'PY'  # add --apply before <<'PY' to prune
from __future__ import annotations

import json, os, shutil, subprocess, sys, tempfile
from pathlib import Path
from urllib.parse import unquote, urlparse

apply = "--apply" in sys.argv[1:]

def main_root() -> Path:
    out = subprocess.check_output(["git", "worktree", "list", "--porcelain"], text=True)
    for line in out.splitlines():
        if line.startswith("worktree "):
            return Path(line[len("worktree "):]).resolve()
    raise SystemExit("Unable to determine main git worktree")

def local_path(uri: str) -> Path | None:
    u = urlparse(uri)
    if u.scheme != "file" or u.netloc not in ("", "localhost"):
        return None
    return Path(unquote(u.path)).resolve()

def is_dead_local(env: dict) -> bool:
    res = (env.get("resources") or {}).get("resources") or []
    paths = [p for r in res if (p := local_path(r.get("folderUri", ""))) is not None]
    return bool(paths) and not any(p.is_dir() for p in paths)

repo_root = main_root()
projects_dir = Path.home() / ".gemini/config/projects"
matches = []
for p in sorted(projects_dir.glob("*.json")):
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except Exception:
        continue
    res = (data.get("projectResources") or {}).get("resources") or []
    if any(local_path((r.get("gitFolder") or {}).get("folderUri", "")) == repo_root for r in res):
        matches.append((p, data))

if not matches:
    raise SystemExit(f"No project JSON matched main repo root: {repo_root}")

backup_dir = None
for p, data in matches:
    envs_obj = data.get("environments")
    if not isinstance(envs_obj, dict) or not isinstance(envs_obj.get("environments"), list):
        print(f"SKIP {p.name}: no environments list"); continue
    envs = envs_obj["environments"]
    dead = [e.get("name", e.get("id", "?")) for e in envs if is_dead_local(e)]
    kept = [e for e in envs if not is_dead_local(e)]
    print(f"PROJECT={data.get('name')} | FILE={p} | total={len(envs)} keep={len(kept)} missing_local={len(dead)}")
    if not dead:
        continue
    if not apply:
        sample = ", ".join(dead[:10]) + (f" (+{len(dead) - 10} more)" if len(dead) > 10 else "")
        print(f"  missing_sample: {sample}"); continue
    if backup_dir is None:
        backup_dir = Path(tempfile.mkdtemp(prefix=f"{repo_root.name}-backup-"))
    backup = backup_dir / p.name
    shutil.copy2(p, backup)
    envs_obj["environments"] = kept
    payload = (json.dumps(data, indent=2) + "\n").encode("utf-8")
    tmp = p.with_suffix(".json.tmp")
    try:
        fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, p.stat().st_mode & 0o777)
        with os.fdopen(fd, "wb") as f:
            f.write(payload)
        os.replace(tmp, p)
    except Exception:
        tmp.unlink(missing_ok=True); raise
    print(f"  pruned -> {len(kept)} (backup: {backup})")
PY
```

Verify by re-running the dry-run above (expect `missing_local=0`), then reopen Antigravity and check **Previous Worktrees**.
