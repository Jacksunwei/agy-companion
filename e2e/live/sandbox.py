"""Isolated sandbox, Codex OAuth loopback trap, and Charter C1/C4 audit helpers."""

from __future__ import annotations

import hashlib
import http.server
import json
import os
import re
import secrets
import shutil
import socketserver
import sqlite3
import sys
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

_E2E_DIR = Path(__file__).resolve().parent.parent
if str(_E2E_DIR) not in sys.path:
    sys.path.insert(0, str(_E2E_DIR))

from e2e.harness import CompanionProcess, IsolatedEnv, find_free_port

MIN_CODEX_TTL_MS = 900_000  # 15 minutes
SANDBOX_REFRESH_SENTINEL = "sandbox-refresh-disabled"
SECRET_PREFIXES = ("AIza", "Bearer ")
SECRET_REGEXES = (
    ("OpenRouter key", re.compile(r"sk-or-v1-[0-9a-fA-F]{32,}")),
)
DEFAULT_AUTH_FILES = (
    "gemini.json",
    "codex.json",
    "ollama.json",
    "openrouter.json",
    "opencode-go.json",
)


def _sha256_or_none(path: Path) -> str | None:
    if not path.is_file():
        return None
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def _chmod_0700(path: Path) -> None:
    if os.name != "nt":
        os.chmod(path, 0o700)


def _chmod_0600(path: Path) -> None:
    if os.name != "nt":
        os.chmod(path, 0o600)


def resolve_host_config_dir() -> Path:
    """Resolve the user's real agy-companion config directory without mutating it."""
    if os.name == "nt":
        appdata = os.environ.get("APPDATA")
        if appdata:
            return Path(appdata) / "agy-companion"
    xdg = os.environ.get("XDG_CONFIG_HOME")
    if xdg:
        return Path(xdg) / "agy-companion"
    return Path.home() / ".config" / "agy-companion"


def resolve_host_gemini_config_path() -> Path:
    """Resolve the user's host ~/.gemini/config/config.json path."""
    return Path.home() / ".gemini" / "config" / "config.json"


@dataclass(frozen=True)
class HostConfigSnapshot:
    """Before/after SHA-256 snapshot of host config files for Charter C4 checks."""

    gemini_config_path: Path
    gemini_config_sha256: str | None
    companion_config_path: Path
    companion_config_sha256: str | None

    @classmethod
    def capture(cls) -> HostConfigSnapshot:
        gemini_path = resolve_host_gemini_config_path()
        companion_path = resolve_host_config_dir() / "config.json"
        return cls(
            gemini_config_path=gemini_path,
            gemini_config_sha256=_sha256_or_none(gemini_path),
            companion_config_path=companion_path,
            companion_config_sha256=_sha256_or_none(companion_path),
        )

    def verify_unchanged(self) -> list[str]:
        violations: list[str] = []
        if _sha256_or_none(self.gemini_config_path) != self.gemini_config_sha256:
            violations.append("host ~/.gemini/config/config.json was modified during live gate")
        if _sha256_or_none(self.companion_config_path) != self.companion_config_sha256:
            violations.append("host agy-companion config.json was modified during live gate")
        return violations


@dataclass(frozen=True)
class CodexPrepResult:
    ok: bool
    scrubbed_json: str | None = None
    ttl_remaining_ms: int = 0
    reason: str | None = None


def prepare_codex_auth_for_sandbox(
    raw_json: str,
    *,
    now_ms: int | None = None,
    min_ttl_ms: int = MIN_CODEX_TTL_MS,
) -> CodexPrepResult:
    """Validate Codex OAuth TTL (>=15m) and scrub refresh_token so sandbox cannot rotate host tokens."""
    try:
        data = json.loads(raw_json)
    except json.JSONDecodeError as exc:
        return CodexPrepResult(ok=False, reason=f"invalid codex.json: {exc}")

    if not isinstance(data, dict):
        return CodexPrepResult(ok=False, reason="codex.json must be a JSON object")

    expires_at_ms = data.get("expires_at_ms")
    if not isinstance(expires_at_ms, int):
        return CodexPrepResult(ok=False, reason="codex.json missing integer expires_at_ms")

    current_ms = int(time.time() * 1000) if now_ms is None else now_ms
    ttl_ms = expires_at_ms - current_ms
    if ttl_ms < min_ttl_ms:
        mins = max(0, ttl_ms // 60_000)
        return CodexPrepResult(
            ok=False,
            ttl_remaining_ms=ttl_ms,
            reason=(
                f"codex.json access token TTL is {mins}m (< 15m minimum); "
                "refresh host Codex session before running live gate"
            ),
        )

    scrubbed = dict(data)
    scrubbed["refresh_token"] = SANDBOX_REFRESH_SENTINEL
    return CodexPrepResult(
        ok=True,
        scrubbed_json=json.dumps(scrubbed, separators=(",", ":")),
        ttl_remaining_ms=ttl_ms,
    )


class _TrapHandler(http.server.BaseHTTPRequestHandler):
    server: CodexOAuthTrapServer

    def _reject(self) -> None:
        self.server.record_hit()
        body = b'{"error":"sandbox_refresh_disabled"}'
        self.send_response(403)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:  # noqa: N802
        self._reject()

    def do_POST(self) -> None:  # noqa: N802
        length = int(self.headers.get("Content-Length", "0") or "0")
        if length > 0:
            self.rfile.read(min(length, 65536))
        self._reject()

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        return


class CodexOAuthTrapServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    """Loopback OAuth trap that fails closed on any refresh attempt inside the sandbox."""

    daemon_threads = True
    allow_reuse_address = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), _TrapHandler)
        self._lock = threading.Lock()
        self._hits = 0
        self._thread = threading.Thread(target=self.serve_forever, daemon=True)
        self._thread.start()

    @property
    def port(self) -> int:
        return int(self.server_address[1])

    @property
    def issuer_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def record_hit(self) -> None:
        with self._lock:
            self._hits += 1

    @property
    def hits(self) -> int:
        with self._lock:
            return self._hits

    def close_trap(self) -> None:
        self.shutdown()
        self.server_close()
        self._thread.join(timeout=2.0)


def _rewrite_config_for_sandbox(raw_cfg: dict[str, Any], proxy_port: int) -> dict[str, Any]:
    cfg = dict(raw_cfg)
    proxy = dict(cfg.get("proxy") or {})
    proxy["host"] = "127.0.0.1"
    proxy["port"] = proxy_port
    cfg["proxy"] = proxy
    cfg["usage_dir"] = None
    cfg["launcher_auto_start"] = False
    return cfg


@dataclass
class LiveSandbox:
    """Isolated runtime environment for live E2E release-gate execution."""

    binary: Path
    host_config_dir: Path = field(default_factory=resolve_host_config_dir)
    env_box: IsolatedEnv = field(init=False)
    host_snapshot: HostConfigSnapshot = field(init=False)
    oauth_trap: CodexOAuthTrapServer = field(init=False)
    proxy_port: int = field(init=False)
    sidecar_port: int = field(init=False)
    ui_token: str = field(init=False)
    process: CompanionProcess | None = field(default=None, init=False)
    configured_providers: set[str] = field(default_factory=set, init=False)
    codex_prep_error: str | None = field(default=None, init=False)
    env: dict[str, str] = field(default_factory=dict, init=False)

    def __enter__(self) -> LiveSandbox:
        self.host_snapshot = HostConfigSnapshot.capture()
        self.env_box = IsolatedEnv(prefix="agyc-gate-")
        self.oauth_trap = CodexOAuthTrapServer()
        self.proxy_port = find_free_port()
        self.sidecar_port = find_free_port()
        self.ui_token = secrets.token_hex(16)

        _chmod_0700(self.env_box.config_dir)
        self.env_box.auth_dir.mkdir(parents=True, exist_ok=True)
        _chmod_0700(self.env_box.auth_dir)

        host_cfg_path = self.host_config_dir / "config.json"
        if host_cfg_path.is_file():
            raw_cfg = json.loads(host_cfg_path.read_text(encoding="utf-8"))
        else:
            raw_cfg = self.env_box.make_config_dict(listen_port=self.proxy_port, include_usage_dir=False)
        sandbox_cfg = _rewrite_config_for_sandbox(raw_cfg, self.proxy_port)
        self.env_box.config_path.write_text(json.dumps(sandbox_cfg, indent=2), encoding="utf-8")
        _chmod_0600(self.env_box.config_path)

        host_auth_dir = self.host_config_dir / "auth"
        provider_by_file = {
            "gemini.json": "gemini",
            "codex.json": "openai-codex",
            "ollama.json": "ollama",
            "openrouter.json": "openrouter",
            "opencode-go.json": "opencode-go",
        }
        for fname in DEFAULT_AUTH_FILES:
            src = host_auth_dir / fname
            if not src.is_file():
                continue
            dst = self.env_box.auth_dir / fname
            if fname == "codex.json":
                prep = prepare_codex_auth_for_sandbox(src.read_text(encoding="utf-8"))
                if not prep.ok or prep.scrubbed_json is None:
                    self.codex_prep_error = prep.reason
                    continue
                dst.write_text(prep.scrubbed_json, encoding="utf-8")
            else:
                shutil.copy2(src, dst)
            _chmod_0600(dst)
            self.configured_providers.add(provider_by_file[fname])

        self.env = self.env_box.build_env(
            extra={
                "ANTIGRAVITY_SIDECAR_WEB_PORT": str(self.sidecar_port),
                "ANTIGRAVITY_SIDECAR_UI_TOKEN": self.ui_token,
                "AGY_COMPANION_CODEX_OAUTH_ISSUER": self.oauth_trap.issuer_url,
                "AGY_COMPANION_NO_UPDATE_CHECK": "1",
                "RUST_LOG": "info",
            }
        )

        self.process = CompanionProcess(
            self.binary,
            port=self.proxy_port,
            config_path=self.env_box.config_path,
            env=self.env,
            cwd=self.env_box.root,
            ready_timeout=20.0,
        )
        self.process.start(wait_for_ready=True)
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        try:
            if self.process is not None:
                self.process.stop()
        finally:
            self.oauth_trap.close_trap()
            self.env_box.close()

    @property
    def proxy_base_url(self) -> str:
        return f"http://127.0.0.1:{self.proxy_port}"

    @property
    def ui_base_url(self) -> str:
        return f"http://127.0.0.1:{self.sidecar_port}"

    @property
    def usage_db_path(self) -> Path:
        return self.env_box.usage_dir / "usage.db"

    @property
    def proxy_log_path(self) -> Path:
        return self.env_box.data_dir / "proxy.log"


def audit_c1_and_c4(
    sandbox: LiveSandbox,
    *,
    scorecard_text: str,
    prompt_canaries: tuple[str, ...],
) -> list[str]:
    """Verify zero prompt/secret retention in DB/logs/scorecard (C1/S9/S2) and unchanged host configs (C4)."""
    findings: list[str] = []
    findings.extend(sandbox.host_snapshot.verify_unchanged())

    if sandbox.oauth_trap.hits > 0:
        findings.append(f"Codex OAuth trap was hit {sandbox.oauth_trap.hits} time(s)")

    blobs: list[tuple[str, str]] = [("scorecard.json", scorecard_text)]

    if sandbox.proxy_log_path.is_file():
        blobs.append(("proxy.log", sandbox.proxy_log_path.read_text(encoding="utf-8", errors="replace")))

    if sandbox.usage_db_path.is_file():
        conn = sqlite3.connect(f"file:{sandbox.usage_db_path}?mode=ro", uri=True)
        try:
            rows = conn.execute("SELECT * FROM usage_events").fetchall()
            blobs.append(("usage.db", "\n".join(str(r) for r in rows)))
        finally:
            conn.close()

    for db_file in sorted(sandbox.env_box.usage_dir.glob("*-quota.db")):
        conn = sqlite3.connect(f"file:{db_file}?mode=ro", uri=True)
        try:
            tables = [
                r[0]
                for r in conn.execute(
                    "SELECT name FROM sqlite_master WHERE type='table'"
                ).fetchall()
            ]
            dump = []
            for tbl in tables:
                dump.extend(str(r) for r in conn.execute(f'SELECT * FROM "{tbl}"').fetchall())
            blobs.append((db_file.name, "\n".join(dump)))
        finally:
            conn.close()

    for label, text in blobs:
        for canary in prompt_canaries:
            if canary and canary in text:
                findings.append(f"C1/S9 violation: prompt canary {canary!r} found in {label}")
        for prefix in SECRET_PREFIXES:
            if prefix in text:
                findings.append(f"C3/S2 violation: secret prefix {prefix!r} found in {label}")
        for pat_name, pat in SECRET_REGEXES:
            if pat.search(text):
                findings.append(f"C3/S2 violation: {pat_name} found in {label}")

    return findings
