"""Runtime config, port allocation, IsolatedEnv, and usage DB helpers."""

from __future__ import annotations

import contextlib
import dataclasses
import errno
import http.client
import json
import os
import shutil
import socket
import sqlite3
import tempfile
import time
from pathlib import Path
from typing import Any

from .http_client import http_raw_request
from .reaper import reap_env_daemons, reap_pidfile_daemon

E2E_DIR = Path(__file__).resolve().parent.parent
DEFAULT_REPO_ROOT = E2E_DIR.parent

SAFE_HOST_ENV_VARS: tuple[str, ...] = (
    "PATH",
    "LANG",
    "LC_ALL",
    "USER",
    "LOGNAME",
    "TERM",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SystemRoot",
    "SYSTEMROOT",
    "SystemDrive",
    "SYSTEMDRIVE",
    "COMSPEC",
    "ComSpec",
    "PATHEXT",
    "WINDIR",
    "ProgramData",
    "PSModulePath",
    "OS",
    "NUMBER_OF_PROCESSORS",
)

STRIPPED_ENV_VARS: tuple[str, ...] = (
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GEMINI_BASE_URL",
    "CLOUD_CODE_URL",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "AGY_COMPANION_CONFIG",
    "AGY_COMPANION_UI_HTML",
    "AGY_COMPANION_CODEX_OAUTH_ISSUER",
    "AGY_COMPANION_CODEX_CALLBACK_PORT",
    "AGY_COMPANION_BIN",
    "AGY_COMPANION_E2E_BIN",
    "AGY_COMPANION_HOOK_ACTIVE",
    "AGY_COMPANION_ALLOW_REMOTE_SSH",
    "AGY_COMPANION_NO_UPDATE_CHECK",
    "AGY_COMPANION_INSTALL_CHANNEL",
    "JETSKI_MCP_ENV_RESTORE_PREFIX",
    "JETSKI_MCP_ENV_RESTORE_VARS",
    "ANTIGRAVITY_EXECUTABLE_DATA_DIR",
    "ANTIGRAVITY_RESOLVING_ENVIRONMENT",
    "ANTIGRAVITY_LS_ADDRESS",
    "ANTIGRAVITY_CSRF_TOKEN",
    "ANTIGRAVITY_SIDECAR_WEB_PORT",
    "ANTIGRAVITY_SIDECAR_UI_TOKEN",
    "SSH_CONNECTION",
    "SSH_CLIENT",
    "ZDOTDIR",
    "SHELL",
    "RUST_LOG",
)


@dataclasses.dataclass
class TestRuntimeConfig:
    """Runtime configuration shared by E2ETestCase instances during a test run."""

    binary_path: Path | None = None
    repo_root: Path = DEFAULT_REPO_ROOT
    default_timeout: float = 30.0
    verbose: bool = False


_RUNTIME_CONFIG = TestRuntimeConfig()


def get_runtime_config() -> TestRuntimeConfig:
    return _RUNTIME_CONFIG


def set_runtime_config(cfg: TestRuntimeConfig) -> None:
    global _RUNTIME_CONFIG
    _RUNTIME_CONFIG = cfg


def resolve_binary(
    cli_binary: str | Path | None = None,
    repo_root: str | Path | None = None,
    env: dict[str, str] | None = None,
) -> Path:
    """Resolve `agy-companion` binary path.

    Precedence:
      1. `--binary` CLI argument
      2. `AGY_COMPANION_E2E_BIN` environment variable
      3. `<repo-root>/target/debug/agy-companion`
    """
    if cli_binary is not None and str(cli_binary).strip():
        return Path(cli_binary).expanduser().resolve()
    source_env = os.environ if env is None else env
    env_bin = source_env.get("AGY_COMPANION_E2E_BIN", "").strip()
    if env_bin:
        return Path(env_bin).expanduser().resolve()
    root = Path(repo_root).expanduser().resolve() if repo_root is not None else DEFAULT_REPO_ROOT
    return root / "target" / "debug" / "agy-companion"


RESERVED_PORT_RANGE = range(24140, 24161)


def find_free_port(host: str = "127.0.0.1") -> int:
    """Allocate an available ephemeral TCP port on loopback, excluding RESERVED_PORT_RANGE."""
    held: list[socket.socket] = []
    try:
        for _ in range(64):
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            sock.bind((host, 0))
            port = int(sock.getsockname()[1])
            if port not in RESERVED_PORT_RANGE:
                sock.close()
                return port
            held.append(sock)
        raise RuntimeError(
            f"Unable to allocate ephemeral port outside {RESERVED_PORT_RANGE.start}..{RESERVED_PORT_RANGE.stop - 1}"
        )
    finally:
        for sock in held:
            try:
                sock.close()
            except OSError:
                pass


def find_key_recursive(obj: Any, target_key: str) -> tuple[bool, Any]:
    """Recursively locate `target_key` inside nested dicts/lists (Guard A4)."""
    if isinstance(obj, dict):
        if target_key in obj:
            return True, obj[target_key]
        for value in obj.values():
            found, res = find_key_recursive(value, target_key)
            if found:
                return True, res
    elif isinstance(obj, list):
        for item in obj:
            found, res = find_key_recursive(item, target_key)
            if found:
                return True, res
    return False, None


def find_all_values_recursive(obj: Any, target_key: str) -> list[Any]:
    """Collect all values for `target_key` across nested dicts/lists."""
    matches: list[Any] = []
    if isinstance(obj, dict):
        if target_key in obj:
            matches.append(obj[target_key])
        for value in obj.values():
            matches.extend(find_all_values_recursive(value, target_key))
    elif isinstance(obj, list):
        for item in obj:
            matches.extend(find_all_values_recursive(item, target_key))
    return matches


def extract_models_list(data: Any) -> list[dict[str, Any]]:
    """Extract `customModels` array from `agy-companion models --json` output (Guard A6)."""
    if not isinstance(data, dict):
        return []
    if isinstance(data.get("customModelsConfig"), dict):
        models = data["customModelsConfig"].get("customModels")
        if isinstance(models, list):
            return [m for m in models if isinstance(m, dict)]
    if isinstance(data.get("customModels"), list):
        return [m for m in data["customModels"] if isinstance(m, dict)]
    return []


class IsolatedEnv:
    """Isolated temporary workspace + sanitized environment for a single E2E test."""

    def __init__(self, prefix: str = "agy-e2e-") -> None:
        self._tempdir = tempfile.TemporaryDirectory(prefix=prefix)
        self.root = Path(self._tempdir.name).resolve()
        self.home_dir = self.root / "home"
        self.config_root = self.root / "config"
        self.config_dir = self.config_root / "agy-companion"
        self.config_path = self.config_dir / "config.json"
        self.auth_dir = self.config_dir / "auth"
        self.gemini_auth_path = self.auth_dir / "gemini.json"
        self.data_root = self.root / "data"
        self.data_dir = self.data_root / "agy-companion"
        self.usage_dir = self.data_dir / "usage"
        self.cache_root = self.root / "cache"
        self.tmp_dir = self.root / "tmp"
        self._spawned_sidecar = False
        for d in (self.home_dir, self.config_dir, self.usage_dir, self.cache_root, self.tmp_dir):
            d.mkdir(parents=True, exist_ok=True)

    def build_env(
        self,
        extra: dict[str, str | None] | None = None,
        *,
        set_config_env: bool = True,
    ) -> dict[str, str]:
        """Construct a clean environment stripped of ambient secrets and proxy vars."""
        env: dict[str, str] = {}
        for key in SAFE_HOST_ENV_VARS:
            val = os.environ.get(key)
            if val is not None:
                env[key] = val
        # Guarantee all stripped vars are absent even if someone added one above.
        for key in STRIPPED_ENV_VARS:
            env.pop(key, None)

        env["HOME"] = str(self.home_dir)
        env["XDG_CONFIG_HOME"] = str(self.config_root)
        env["XDG_DATA_HOME"] = str(self.data_root)
        env["XDG_CACHE_HOME"] = str(self.cache_root)
        env["TMPDIR"] = str(self.tmp_dir)
        env["TEMP"] = str(self.tmp_dir)
        env["TMP"] = str(self.tmp_dir)
        env["APPDATA"] = str(self.config_root)
        env["LOCALAPPDATA"] = str(self.data_root)
        env["USERPROFILE"] = str(self.home_dir)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        env["AGY_COMPANION_NO_UPDATE_CHECK"] = "1"
        if set_config_env:
            env["AGY_COMPANION_CONFIG"] = str(self.config_path)

        if extra:
            for key, val in extra.items():
                if val is None:
                    env.pop(key, None)
                else:
                    env[key] = val
        if not (extra and "AGY_HOST_SURFACE" in extra):
            env.setdefault("AGY_HOST_SURFACE", "desktop")
        return env

    def make_config_dict(
        self,
        *,
        listen_host: str = "127.0.0.1",
        listen_port: int | None = None,
        base_url: str = "https://generativelanguage.googleapis.com",
        default_model: str = "gemini-helium",
        enabled_models: list[str] | None = None,
        timeout_secs: int = 900,
        usage_dir: str | Path | None = None,
        include_usage_dir: bool = True,
        schema_version: int = 1,
        cloudcode_upstream_url: str | None = None,
        launcher_auto_start: bool | None = None,
        codex_base_url: str | None = None,
        codex_enabled_models: list[str] | None = None,
        ollama_base_url: str | None = None,
        ollama_default_model: str | None = None,
        ollama_enabled_models: list[str] | None = None,
    ) -> dict[str, Any]:
        """Build a nested schema_version=1 non-secret config dict pointing at isolated usage_dir by default."""
        gemini_cfg: dict[str, Any] = {
            "base_url": base_url,
            "default_model": default_model,
            "timeout_secs": timeout_secs,
        }
        if enabled_models is not None:
            gemini_cfg["enabled_models"] = list(enabled_models)
        providers_cfg: dict[str, Any] = {"gemini": gemini_cfg}
        if codex_base_url is not None or codex_enabled_models is not None:
            codex_cfg: dict[str, Any] = {}
            if codex_base_url is not None:
                codex_cfg["base_url"] = codex_base_url
            if codex_enabled_models is not None:
                codex_cfg["enabled_models"] = list(codex_enabled_models)
            providers_cfg["codex"] = codex_cfg
        if (
            ollama_base_url is not None
            or ollama_default_model is not None
            or ollama_enabled_models is not None
        ):
            ollama_cfg: dict[str, Any] = {}
            if ollama_base_url is not None:
                ollama_cfg["base_url"] = ollama_base_url
            if ollama_default_model is not None:
                ollama_cfg["default_model"] = ollama_default_model
            if ollama_enabled_models is not None:
                ollama_cfg["enabled_models"] = list(ollama_enabled_models)
            providers_cfg["ollama"] = ollama_cfg
        resolved_port = listen_port if listen_port is not None else find_free_port()
        cfg: dict[str, Any] = {
            "schema_version": schema_version,
            "proxy": {
                "host": listen_host,
                "port": resolved_port,
            },
            "cloudcode": {
                "upstream": cloudcode_upstream_url if cloudcode_upstream_url is not None else "auto",
            },
            "providers": providers_cfg,
        }
        if launcher_auto_start is not None:
            cfg["launcher_auto_start"] = launcher_auto_start
        if usage_dir is not None:
            cfg["usage_dir"] = str(usage_dir)
        elif include_usage_dir:
            cfg["usage_dir"] = str(self.usage_dir)
        return cfg

    def write_config(
        self,
        data: dict[str, Any] | str,
        *,
        mode: int = 0o600,
        path: Path | None = None,
        mtime_offset_secs: float | None = None,
    ) -> Path:
        """Atomically write config JSON (or raw text) with explicit Unix permissions & optional mtime offset."""
        target = path if path is not None else self.config_path
        target.parent.mkdir(parents=True, exist_ok=True)
        raw_text = data if isinstance(data, str) else (json.dumps(data, indent=2) + "\n")
        fd, tmp_name = tempfile.mkstemp(prefix=".cfg-", suffix=".tmp", dir=str(target.parent))
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                handle.write(raw_text)
            os.chmod(tmp_name, mode)
            os.replace(tmp_name, target)
            os.chmod(target, mode)
        except Exception:
            try:
                os.unlink(tmp_name)
            except (OSError, ValueError):
                pass
            raise
        if mtime_offset_secs is not None:
            ts = time.time() + mtime_offset_secs
            os.utime(target, (ts, ts))
        return target

    @staticmethod
    def auth_dir_for_config(config_path: Path) -> Path:
        """Derive the sibling auth/ directory for a given config.json path."""
        return config_path.parent / "auth"

    def gemini_auth_path_for(self, config_path: Path | None = None) -> Path:
        """Return sibling auth/gemini.json path for config_path (or default self.config_path)."""
        target_cfg = config_path if config_path is not None else self.config_path
        return self.auth_dir_for_config(target_cfg) / "gemini.json"

    def codex_auth_path_for(self, config_path: Path | None = None) -> Path:
        """Return sibling auth/codex.json path for config_path (or default self.config_path)."""
        target_cfg = config_path if config_path is not None else self.config_path
        return self.auth_dir_for_config(target_cfg) / "codex.json"

    def ollama_auth_path_for(self, config_path: Path | None = None) -> Path:
        """Return sibling auth/ollama.json path for config_path (or default self.config_path)."""
        target_cfg = config_path if config_path is not None else self.config_path
        return self.auth_dir_for_config(target_cfg) / "ollama.json"

    def _write_api_key_auth(
        self,
        target: Path,
        api_key: str,
        *,
        mode: int = 0o600,
        dir_mode: int = 0o700,
        schema_version: int = 1,
        mtime_offset_secs: float | None = None,
    ) -> Path:
        target.parent.mkdir(parents=True, exist_ok=True)
        if os.name != "nt":
            os.chmod(target.parent, dir_mode)
        raw_text = json.dumps({"schema_version": schema_version, "api_key": api_key}, indent=2) + "\n"
        fd, tmp_name = tempfile.mkstemp(prefix=".auth-", suffix=".tmp", dir=str(target.parent))
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                handle.write(raw_text)
            if os.name != "nt":
                os.chmod(tmp_name, mode)
            os.replace(tmp_name, target)
            if os.name != "nt":
                os.chmod(target, mode)
        except Exception:
            try:
                os.unlink(tmp_name)
            except (OSError, ValueError):
                pass
            raise
        if mtime_offset_secs is not None:
            ts = time.time() + mtime_offset_secs
            os.utime(target, (ts, ts))
        return target

    def write_gemini_auth(
        self,
        api_key: str,
        *,
        config_path: Path | None = None,
        mode: int = 0o600,
        dir_mode: int = 0o700,
        schema_version: int = 1,
        mtime_offset_secs: float | None = None,
    ) -> Path:
        """Atomically write sibling auth/gemini.json with 0700 dir / 0600 file permissions on POSIX."""
        return self._write_api_key_auth(
            self.gemini_auth_path_for(config_path),
            api_key,
            mode=mode,
            dir_mode=dir_mode,
            schema_version=schema_version,
            mtime_offset_secs=mtime_offset_secs,
        )

    def write_ollama_auth(
        self,
        api_key: str,
        *,
        config_path: Path | None = None,
        mode: int = 0o600,
        dir_mode: int = 0o700,
        schema_version: int = 1,
        mtime_offset_secs: float | None = None,
    ) -> Path:
        """Atomically write sibling auth/ollama.json with 0700 dir / 0600 file permissions on POSIX."""
        return self._write_api_key_auth(
            self.ollama_auth_path_for(config_path),
            api_key,
            mode=mode,
            dir_mode=dir_mode,
            schema_version=schema_version,
            mtime_offset_secs=mtime_offset_secs,
        )

    @staticmethod
    def bump_mtime(path: Path, delta: float = 2.0) -> float:
        """Strictly advance a file's mtime for deterministic hot-reload tests (Guard A14)."""
        st = os.stat(path)
        new_ts = max(st.st_mtime, time.time()) + delta
        os.utime(path, (new_ts, new_ts))
        return new_ts

    def usage_files(self, usage_dir: Path | None = None) -> list[Path]:
        target_dir = usage_dir if usage_dir is not None else self.usage_dir
        return usage_files(target_dir)

    def read_usage_events(self, usage_dir: Path | None = None) -> list[dict[str, Any]]:
        target_dir = usage_dir if usage_dir is not None else self.usage_dir
        events: list[dict[str, Any]] = []
        for db_path in usage_files(target_dir):
            events.extend(_read_usage_events_from_db(db_path))
        return events

    def close(self) -> None:
        if os.name == "nt":
            pid_file = self.data_dir / "proxy.pid"
            has_pid = pid_file.exists() and not pid_file.is_symlink()
            has_log = (self.data_dir / "proxy.log").exists()
            if has_pid:
                reap_pidfile_daemon(pid_file, timeout=2.0)
            if (
                self._spawned_sidecar
                or has_pid
                or has_log
                or any(self.root.rglob("proxy.pid"))
                or any(self.root.rglob("proxy.log"))
            ):
                reap_env_daemons(self.root, timeout=2.0)
            for attempt in range(10):
                try:
                    self._tempdir.cleanup()
                    return
                except PermissionError:
                    if attempt == 9:
                        reap_env_daemons(self.root, timeout=1.0)
                        shutil.rmtree(self._tempdir.name, ignore_errors=True)
                        return
                    reap_env_daemons(self.root, timeout=1.0)
                    time.sleep(0.05)
            return

        pid_file = self.data_dir / "proxy.pid"
        log_file = self.data_dir / "proxy.log"
        has_pid = pid_file.exists() or pid_file.is_symlink()
        has_log = log_file.exists() or log_file.is_symlink()
        if has_pid:
            reap_pidfile_daemon(pid_file, timeout=2.0)
        if (
            self._spawned_sidecar
            or has_pid
            or has_log
            or any(self.root.rglob("proxy.pid"))
            or any(self.root.rglob("proxy.log"))
        ):
            reap_env_daemons(self.root, timeout=2.0)

        for attempt in range(10):
            try:
                self._tempdir.cleanup()
                return
            except OSError as exc:
                if exc.errno not in (errno.ENOTEMPTY, errno.EBUSY) or attempt == 9:
                    raise
                reap_pidfile_daemon(pid_file, timeout=1.0)
                reap_env_daemons(self.root, timeout=1.0)
                time.sleep(0.05)

    def __enter__(self) -> IsolatedEnv:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()


USAGE_DB_FILENAME = "usage.db"
USAGE_SQLITE_FILENAMES: tuple[str, ...] = (
    "usage.db",
    "usage.db-wal",
    "usage.db-shm",
    "usage.db-journal",
)
_USAGE_EVENT_COLUMNS: tuple[str, ...] = (
    "timestamp_utc",
    "request_id",
    "provider",
    "model",
    "input_tokens",
    "output_tokens",
    "cached_tokens",
    "reasoning_tokens",
    "latency_ms",
    "source",
)


def usage_files(usage_dir: Path) -> list[Path]:
    """Return `[<usage_dir>/usage.db]` when present as a regular non-symlink file."""
    if not usage_dir.exists():
        return []
    db_path = usage_dir / USAGE_DB_FILENAME
    if db_path.is_file() and not db_path.is_symlink():
        return [db_path]
    return []


def usage_storage_files(usage_dir: Path) -> list[Path]:
    """Return all existing regular SQLite files (`usage.db`, `-wal`, `-shm`, `-journal`)."""
    if not usage_dir.exists():
        return []
    found: list[Path] = []
    for name in USAGE_SQLITE_FILENAMES:
        candidate = usage_dir / name
        if candidate.is_file() and not candidate.is_symlink():
            found.append(candidate)
    return found


def read_usage_raw_bytes(usage_dir: Path) -> bytes:
    """Concatenate raw bytes across `usage.db` and any existing SQLite sidecars."""
    chunks: list[bytes] = []
    for path in usage_storage_files(usage_dir):
        try:
            chunks.append(path.read_bytes())
        except FileNotFoundError:
            continue
    return b"".join(chunks)


def open_usage_db_readonly(db_path: Path, *, timeout: float = 2.0) -> sqlite3.Connection:
    """Open a SQLite usage database strictly read-only via RFC 3986 file URI."""
    uri = f"{db_path.resolve().as_uri()}?mode=ro"
    return sqlite3.connect(uri, uri=True, timeout=timeout)


def _read_usage_events_from_db(db_path: Path) -> list[dict[str, Any]]:
    with contextlib.closing(open_usage_db_readonly(db_path)) as conn:
        cur = conn.execute(
            "SELECT timestamp_utc, request_id, provider, model, "
            "input_tokens, output_tokens, cached_tokens, reasoning_tokens, "
            "latency_ms, source "
            "FROM usage_events ORDER BY id ASC"
        )
        rows = cur.fetchall()
    return [dict(zip(_USAGE_EVENT_COLUMNS, row)) for row in rows]


def poll_usage_events(
    usage_dir: Path,
    *,
    min_count: int = 1,
    timeout: float = 2.0,
    interval: float = 0.02,
) -> tuple[list[Path], list[dict[str, Any]]]:
    """Poll `<usage_dir>/usage.db` until at least `min_count` valid usage rows exist (Guard A13)."""
    deadline = time.monotonic() + timeout
    last_files: list[Path] = []
    last_events: list[dict[str, Any]] = []
    while True:
        files = usage_files(usage_dir)
        events: list[dict[str, Any]] = []
        parse_ok = True
        for db_path in files:
            try:
                events.extend(_read_usage_events_from_db(db_path))
            except (sqlite3.OperationalError, sqlite3.DatabaseError, OSError):
                parse_ok = False
                break
        last_files = files
        last_events = events
        if parse_ok and len(events) >= min_count:
            return files, events
        if time.monotonic() >= deadline:
            return last_files, last_events
        time.sleep(interval)


def poll_stats(
    port: int,
    *,
    host: str = "127.0.0.1",
    min_requests: int = 1,
    timeout: float = 2.0,
    interval: float = 0.02,
) -> dict[str, Any]:
    """Poll `GET /api/stats` until `requests >= min_requests` (Guard A13 SSE EOF race guard)."""
    deadline = time.monotonic() + timeout
    last_stats: dict[str, Any] = {}
    while True:
        try:
            resp = http_raw_request(host, port, "GET", "/api/stats", timeout=1.0)
            if resp.status == 200:
                data = resp.json()
                if isinstance(data, dict):
                    last_stats = data
                    usage = data.get("usage")
                    reqs = usage.get("requests") if isinstance(usage, dict) else None
                    if isinstance(reqs, int) and not isinstance(reqs, bool) and reqs >= min_requests:
                        return data
        except (OSError, ValueError, json.JSONDecodeError, http.client.HTTPException):
            pass
        if time.monotonic() >= deadline:
            return last_stats
        time.sleep(interval)
