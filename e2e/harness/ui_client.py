"""E2ETestCase base class and Sidecar Web UI HTTP process client."""

from __future__ import annotations

import contextlib
import json
import os
import signal
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from typing import Any

try:
    from mock_gemini import MockGeminiServer, MockHealthServer
except ImportError:
    from e2e.mock_gemini import MockGeminiServer, MockHealthServer

from . import env as _env
from .env import IsolatedEnv, find_free_port, resolve_binary
from .http_client import HttpResponse, http_raw_request
from .process import CompanionProcess, MockConnectProxy, _is_addr_in_use_text
from .reaper import register_pidfile_cleanup


class E2ETestCase(unittest.TestCase):
    """Base TestCase for all E2E suites with deterministic ExitStack resource teardown."""

    SUITE: str = ""
    TIER: int = 0
    FEATURE: str = "GENERIC"

    def setUp(self) -> None:
        super().setUp()
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.cfg = _env.get_runtime_config()

    @property
    def repo_root(self) -> Path:
        return self.cfg.repo_root

    def require_binary(self) -> Path:
        binary = self.cfg.binary_path
        if binary is None:
            binary = resolve_binary(repo_root=self.cfg.repo_root)
        self.assertTrue(
            binary.is_file() and os.access(binary, os.X_OK),
            f"agy-companion binary is missing or not executable: {binary}",
        )
        return binary

    def make_env(self) -> IsolatedEnv:
        return self.stack.enter_context(IsolatedEnv())

    def register_pidfile_cleanup(
        self,
        pid_path: Path | None = None,
        *,
        env: IsolatedEnv | None = None,
        expected_binary: str | Path | None = None,
        expected_cmdline_substr: str | None = None,
        timeout: float = 3.0,
    ) -> Path:
        """Register detached-daemon `proxy.pid` cleanup on `self.stack` (call AFTER `make_env()`)."""
        if pid_path is None:
            if env is None:
                raise ValueError("register_pidfile_cleanup requires either pid_path or env")
            pid_path = env.data_dir / "proxy.pid"
        if expected_binary is None and expected_cmdline_substr is None:
            expected_binary = self.cfg.binary_path
        return register_pidfile_cleanup(
            self.stack,
            pid_path,
            expected_binary=expected_binary,
            expected_cmdline_substr=expected_cmdline_substr,
            timeout=timeout,
        )

    def start_mock_connect_proxy(
        self,
        *,
        host: str = "127.0.0.1",
        port: int = 0,
    ) -> MockConnectProxy:
        return self.stack.enter_context(MockConnectProxy(host=host, port=port))

    def start_mock_gemini(
        self,
        *,
        host: str = "127.0.0.1",
        port: int = 0,
        expected_api_key: str | None = None,
        default_usage: dict[str, int] | None = None,
    ) -> MockGeminiServer:
        return self.stack.enter_context(
            MockGeminiServer(
                host=host,
                port=port,
                expected_api_key=expected_api_key,
                default_usage=default_usage,
            )
        )

    def start_mock_health(
        self,
        *,
        version: str = "0.1.0",
        protocol_version: int = 1,
        status: str = "ok",
        health_status: int = 200,
        port: int = 0,
        stats_payload: dict[str, Any] | None = None,
    ) -> MockHealthServer:
        return self.stack.enter_context(
            MockHealthServer(
                version=version,
                protocol_version=protocol_version,
                status=status,
                health_status=health_status,
                port=port,
                stats_payload=stats_payload,
            )
        )

    def start_proxy(
        self,
        env_obj: IsolatedEnv,
        *,
        config_path: Path | None = None,
        port: int | None = None,
        extra_env: dict[str, str | None] | None = None,
        extra_args: tuple[str, ...] = (),
        pass_port_flag: bool = True,
        pass_config_flag: bool = True,
        set_config_env: bool = True,
    ) -> CompanionProcess:
        binary = self.require_binary()
        proc_env = env_obj.build_env(extra=extra_env, set_config_env=set_config_env)
        cfg_path = config_path if config_path is not None else env_obj.config_path
        proc = CompanionProcess(
            binary=binary,
            env=proc_env,
            port=port,
            config_path=cfg_path,
            extra_args=extra_args,
            ready_timeout=min(10.0, self.cfg.default_timeout),
            pass_port_flag=pass_port_flag,
            pass_config_flag=pass_config_flag,
        )
        return self.stack.enter_context(proc)

    def start_sidecar_ui(
        self,
        env_obj: IsolatedEnv,
        *,
        config_path: Path | None = None,
        extra_env: dict[str, str | None] | None = None,
        extra_args: tuple[str, ...] | list[str] = (),
        pass_config_flag: bool = True,
        set_config_env: bool = True,
        token: str = "e2e-sidecar-token",
        cwd: Path | None = None,
    ) -> SidecarUiClient:
        """Start `agy-companion serve --adopt-running` with the Sidecar Web UI enabled."""
        binary = self.require_binary()
        env_obj._spawned_sidecar = True
        sidecar_port = find_free_port()
        cmd = [str(binary), "serve", "--adopt-running"]
        if pass_config_flag:
            cfg = config_path if config_path is not None else env_obj.config_path
            cmd.extend(["--config", str(cfg)])
        cmd.extend(extra_args)
        merged_extra: dict[str, str | None] = {
            "ANTIGRAVITY_SIDECAR_WEB_PORT": str(sidecar_port),
            "ANTIGRAVITY_SIDECAR_UI_TOKEN": token,
        }
        if extra_env:
            merged_extra.update(extra_env)
        proc_env = env_obj.build_env(extra=merged_extra, set_config_env=set_config_env)
        client = SidecarUiClient(
            cmd,
            env=proc_env,
            sidecar_port=sidecar_port,
            token=token,
            ready_timeout=min(10.0, self.cfg.default_timeout),
            cwd=cwd,
        )
        return self.stack.enter_context(client)


class SidecarUiClient:
    """Client managing a real `agy-companion serve` Sidecar Web UI HTTP process."""

    def __init__(
        self,
        cmd: list[str],
        *,
        env: dict[str, str],
        sidecar_port: int,
        token: str,
        ready_timeout: float = 10.0,
        cwd: Path | None = None,
        allow_port_retry: bool = True,
    ) -> None:
        self.cmd = list(cmd)
        self.env = dict(env)
        self.sidecar_port = int(sidecar_port)
        self.token = token
        self.ready_timeout = float(ready_timeout)
        self.cwd = cwd
        self.allow_port_retry = bool(allow_port_retry)
        self._proc: subprocess.Popen[bytes] | None = None
        self._stderr_lock = threading.Lock()
        self._stderr_chunks: list[bytes] = []
        self._stderr_file: Any | None = None
        self._stderr_thread: threading.Thread | None = None

    @staticmethod
    def is_tool_error(res: dict[str, Any]) -> bool:
        return bool(res.get("isError"))

    @property
    def pid(self) -> int | None:
        return self._proc.pid if self._proc is not None else None

    @property
    def stderr_text(self) -> str:
        with self._stderr_lock:
            if self._stderr_file is not None:
                with contextlib.suppress(OSError, ValueError):
                    self._stderr_file.flush()
                    self._stderr_file.seek(0)
                    return self._stderr_file.read().decode("utf-8", errors="replace")
            chunks = list(self._stderr_chunks)
        return b"".join(chunks).decode("utf-8", errors="replace")

    @staticmethod
    def _has_bind_failure(text: str) -> bool:
        lowered = text.lower()
        return "failed to start sidecar web ui server" in lowered or _is_addr_in_use_text(lowered)

    def start(self) -> SidecarUiClient:
        attempts = (
            3
            if self.allow_port_retry and "ANTIGRAVITY_SIDECAR_WEB_PORT" in self.env
            else 1
        )
        for attempt in range(attempts):
            if attempt > 0:
                self.sidecar_port = find_free_port()
                self.env["ANTIGRAVITY_SIDECAR_WEB_PORT"] = str(self.sidecar_port)

            with self._stderr_lock:
                self._stderr_chunks = []
                self._stderr_file = None
            self._stderr_thread = None

            if os.name == "nt":
                # Avoid Windows CRT pipe-close deadlocks when detached bootstrap daemons
                # inherit stderr handles (bInheritHandles=TRUE).
                stderr_file = tempfile.TemporaryFile()
                with self._stderr_lock:
                    self._stderr_file = stderr_file
                kwargs: dict[str, Any] = {
                    "stdin": subprocess.DEVNULL,
                    "stdout": subprocess.DEVNULL,
                    "stderr": stderr_file,
                    "env": self.env,
                }
                if self.cwd is not None:
                    kwargs["cwd"] = str(self.cwd)
                self._proc = subprocess.Popen(self.cmd, **kwargs)
            else:
                kwargs = {
                    "stdin": subprocess.DEVNULL,
                    "stdout": subprocess.DEVNULL,
                    "stderr": subprocess.PIPE,
                    "env": self.env,
                    "bufsize": 0,
                    "start_new_session": True,
                }
                if self.cwd is not None:
                    kwargs["cwd"] = str(self.cwd)
                self._proc = subprocess.Popen(self.cmd, **kwargs)
                stderr_pipe = self._proc.stderr
                assert stderr_pipe is not None

                def _drain_stderr() -> None:
                    if stderr_pipe is None:
                        return
                    try:
                        while True:
                            chunk = stderr_pipe.read(4096)
                            if not chunk:
                                break
                            with self._stderr_lock:
                                self._stderr_chunks.append(chunk)
                    except (OSError, ValueError):
                        pass

                self._stderr_thread = threading.Thread(target=_drain_stderr, daemon=True)
                self._stderr_thread.start()

            deadline = time.monotonic() + self.ready_timeout
            last_err: str = "not ready"
            should_retry = False
            try:
                while time.monotonic() < deadline:
                    if self._proc.poll() is not None:
                        rc = self._proc.returncode
                        self.close()
                        err_text = self.stderr_text
                        if self._has_bind_failure(err_text):
                            if attempt + 1 < attempts:
                                should_retry = True
                                break
                            raise TimeoutError(
                                f"Sidecar UI on 127.0.0.1:{self.sidecar_port} failed to bind ({rc}): {err_text}"
                            )
                        raise RuntimeError(
                            f"Sidecar UI process exited early ({rc}): {err_text}"
                        )
                    if self._has_bind_failure(self.stderr_text):
                        self.close()
                        err_text = self.stderr_text
                        if attempt + 1 < attempts:
                            should_retry = True
                            break
                        raise TimeoutError(
                            f"Sidecar UI on 127.0.0.1:{self.sidecar_port} failed to bind: {err_text}"
                        )
                    try:
                        resp = http_raw_request("127.0.0.1", self.sidecar_port, "GET", "/", timeout=1.0)
                    except OSError as exc:
                        last_err = str(exc)
                        time.sleep(0.02)
                        continue
                    if self._has_bind_failure(self.stderr_text):
                        self.close()
                        err_text = self.stderr_text
                        if attempt + 1 < attempts:
                            should_retry = True
                            break
                        raise TimeoutError(
                            f"Sidecar UI on 127.0.0.1:{self.sidecar_port} failed to bind: {err_text}"
                        )
                    nosniff = (
                        (resp.header("x-content-type-options") or "").strip().lower() == "nosniff"
                    )
                    csp = (resp.header("content-security-policy") or "").lower()
                    has_csp = "default-src 'none'" in csp
                    if resp.status == 200 and nosniff and has_csp:
                        return self
                    last_err = f"HTTP {resp.status} (nosniff={nosniff}, csp_default_none={has_csp})"
                    time.sleep(0.02)

                if should_retry:
                    continue

                self.close()
                err_text = self.stderr_text
                if self._has_bind_failure(err_text) and attempt + 1 < attempts:
                    continue
                raise TimeoutError(
                    f"Sidecar UI on 127.0.0.1:{self.sidecar_port} not ready within {self.ready_timeout}s: "
                    f"{last_err}\nstderr:\n{err_text}"
                )
            except BaseException:
                self.close()
                raise

        raise TimeoutError(
            f"Sidecar UI on 127.0.0.1:{self.sidecar_port} failed after {attempts} attempts\n"
            f"stderr:\n{self.stderr_text}"
        )

    def get_html(self, *, timeout: float = 5.0) -> HttpResponse:
        return http_raw_request("127.0.0.1", self.sidecar_port, "GET", "/", timeout=timeout)

    def call_api(
        self,
        name: str,
        arguments: dict[str, Any] | None = None,
        *,
        token: str | None = None,
        content_type: str = "application/json",
        timeout: float = 10.0,
    ) -> HttpResponse:
        eff_token = self.token if token is None else token
        headers: dict[str, str] = {"Content-Type": content_type}
        if eff_token:
            headers["X-Sidecar-Token"] = eff_token
        body = json.dumps(arguments or {}).encode("utf-8")
        return http_raw_request(
            "127.0.0.1",
            self.sidecar_port,
            "POST",
            f"/_api/{name}",
            headers=headers,
            body=body,
            timeout=timeout,
        )

    def call_tool_raw(
        self,
        name: str,
        arguments: dict[str, Any] | None = None,
        *,
        timeout: float = 10.0,
    ) -> dict[str, Any]:
        resp = self.call_api(name, arguments, timeout=timeout)
        try:
            payload = resp.json()
        except Exception:
            payload = {"ok": False, "error": resp.text}
        return {
            "isError": resp.status >= 400,
            "status": resp.status,
            "structuredContent": payload,
            "content": [{"type": "text", "text": json.dumps(payload)}],
        }

    def call_tool(
        self,
        name: str,
        arguments: dict[str, Any] | None = None,
        *,
        timeout: float = 10.0,
    ) -> dict[str, Any]:
        res = self.call_tool_raw(name, arguments, timeout=timeout)
        if res["isError"]:
            raise RuntimeError(f"Sidecar API /_api/{name} failed (HTTP {res['status']}): {res['structuredContent']}")
        return res

    def save_settings_smart(
        self,
        *,
        listen_host: str | None = None,
        listen_port: int | None = None,
        base_url: str | None = None,
        default_model: str | None = None,
        api_key: str | None = None,
        clear_api_key: bool = False,
        cloudcode_upstream_url: str | None = None,
        cloudcode_upstream: str | None = None,
        enabled_models: list[str] | None = None,
        account_plan: str | None = None,
        ollama_api_key: str | None = None,
        clear_ollama_api_key: bool = False,
        ollama_base_url: str | None = None,
        ollama_default_model: str | None = None,
        ollama_enabled_models: list[str] | None = None,
        raw: bool = False,
        timeout: float = 10.0,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {}
        proxy: dict[str, Any] = {}
        if listen_host is not None:
            proxy["host"] = listen_host
        if listen_port is not None:
            proxy["port"] = listen_port
        if proxy:
            payload["proxy"] = proxy
        upstream = cloudcode_upstream if cloudcode_upstream is not None else cloudcode_upstream_url
        if upstream is not None:
            payload["cloudcode"] = {"upstream": upstream}
        if account_plan is not None:
            payload["account_plan"] = account_plan
        providers: dict[str, Any] = {}
        gemini: dict[str, Any] = {}
        if clear_api_key:
            gemini["api_key"] = "clear"
        elif api_key is not None:
            gemini["api_key"] = {"set": api_key}
        if base_url is not None:
            gemini["base_url"] = base_url
        if default_model is not None:
            gemini["default_model"] = default_model
        if enabled_models is not None:
            gemini["enabled_models"] = list(enabled_models)
        if gemini:
            providers["gemini"] = gemini
        ollama: dict[str, Any] = {}
        if clear_ollama_api_key:
            ollama["api_key"] = "clear"
        elif ollama_api_key is not None:
            ollama["api_key"] = {"set": ollama_api_key}
        if ollama_base_url is not None:
            ollama["base_url"] = ollama_base_url
        if ollama_default_model is not None:
            ollama["default_model"] = ollama_default_model
        if ollama_enabled_models is not None:
            ollama["enabled_models"] = list(ollama_enabled_models)
        if ollama:
            providers["ollama"] = ollama
        if providers:
            payload["providers"] = providers
        if raw:
            return self.call_tool_raw("save_settings", payload, timeout=timeout)
        return self.call_tool("save_settings", payload, timeout=timeout)

    def close(self) -> None:
        proc = self._proc
        self._proc = None
        if proc is not None and proc.poll() is None:
            if os.name != "nt":
                with contextlib.suppress(OSError):
                    os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
            with contextlib.suppress(OSError):
                proc.terminate()
            try:
                proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                if os.name != "nt":
                    with contextlib.suppress(OSError):
                        os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                with contextlib.suppress(OSError):
                    proc.kill()
                with contextlib.suppress(subprocess.TimeoutExpired):
                    proc.wait(timeout=2.0)
        if self._stderr_thread is not None:
            self._stderr_thread.join(timeout=1.0)
            self._stderr_thread = None
        if proc is not None and proc.stderr is not None:
            with contextlib.suppress(OSError):
                proc.stderr.close()
        with self._stderr_lock:
            if self._stderr_file is not None:
                with contextlib.suppress(OSError, ValueError):
                    self._stderr_file.flush()
                    self._stderr_file.seek(0)
                    self._stderr_chunks = [self._stderr_file.read()]
                with contextlib.suppress(OSError):
                    self._stderr_file.close()
                self._stderr_file = None

    def __enter__(self) -> SidecarUiClient:
        return self.start()

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()
