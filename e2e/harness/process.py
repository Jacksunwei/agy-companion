"""Managed companion subprocess and loopback HTTP CONNECT proxy mock."""

from __future__ import annotations

import contextlib
import os
import signal
import socketserver
import subprocess
import tempfile
import threading
import time
from pathlib import Path
from typing import Any

from .env import find_free_port
from .http_client import http_raw_request
from .reaper import _ACTIVE_COMPANION_LOCK, _ACTIVE_COMPANION_PIDS

_ADDR_IN_USE_TOKENS: tuple[str, ...] = (
    "address already in use",
    "eaddrinuse",
    "wsaeaddrinuse",
    "addrinuse",
    "only one usage of each socket address",
    "os error 10048",
)


def _is_addr_in_use_text(text: str) -> bool:
    """Return True when error/stderr text indicates a TCP bind collision across OSes."""
    lowered = text.lower()
    return any(tok in lowered for tok in _ADDR_IN_USE_TOKENS)


class CompanionStartError(RuntimeError):
    """Raised when `CompanionProcess` fails to start or crashes before readiness."""


class CompanionProcess:
    """Managed subprocess for `agy-companion serve` (or a `custom_cmd` for self-tests)."""

    def __init__(
        self,
        binary: str | Path | None = None,
        *,
        env: dict[str, str] | None = None,
        port: int | None = None,
        config_path: str | Path | None = None,
        extra_args: tuple[str, ...] | list[str] = (),
        ready_timeout: float = 10.0,
        ready_path: str = "/health",
        custom_cmd: list[str] | None = None,
        cwd: str | Path | None = None,
        pass_port_flag: bool = True,
        pass_config_flag: bool = True,
    ) -> None:
        self._binary = Path(binary) if binary is not None else None
        self._env = env
        self._explicit_port = port
        self.port: int = port if port is not None else find_free_port()
        self._config_path = Path(config_path) if config_path is not None else None
        self._extra_args = list(extra_args)
        self._ready_timeout = ready_timeout
        self._ready_path = ready_path
        self._custom_cmd = list(custom_cmd) if custom_cmd is not None else None
        self._cwd = str(cwd) if cwd is not None else None
        self._pass_port_flag = pass_port_flag
        self._pass_config_flag = pass_config_flag

        self._proc: subprocess.Popen[bytes] | None = None
        self._lock = threading.Lock()
        self._stdout_lines: list[str] = []
        self._stderr_lines: list[str] = []
        self._stdout_file: Any | None = None
        self._stderr_file: Any | None = None
        self._stdout_thread: threading.Thread | None = None
        self._stderr_thread: threading.Thread | None = None
        self._stopped = False

    @property
    def host(self) -> str:
        return "127.0.0.1"

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    @property
    def pid(self) -> int | None:
        return self._proc.pid if self._proc is not None else None

    @property
    def proc(self) -> subprocess.Popen[bytes] | None:
        return self._proc

    @property
    def returncode(self) -> int | None:
        return self._proc.poll() if self._proc is not None else None

    @property
    def stdout_text(self) -> str:
        with self._lock:
            if self._stdout_file is not None:
                try:
                    self._stdout_file.flush()
                    self._stdout_file.seek(0)
                    return self._stdout_file.read().decode("utf-8", errors="replace")
                except (OSError, ValueError):
                    pass
            return "".join(self._stdout_lines)

    @property
    def stderr_text(self) -> str:
        with self._lock:
            if self._stderr_file is not None:
                try:
                    self._stderr_file.flush()
                    self._stderr_file.seek(0)
                    return self._stderr_file.read().decode("utf-8", errors="replace")
                except (OSError, ValueError):
                    pass
            return "".join(self._stderr_lines)

    def _build_cmd(self) -> list[str]:
        if self._custom_cmd is not None:
            return [arg.replace("{port}", str(self.port)) for arg in self._custom_cmd]
        if self._binary is None:
            raise CompanionStartError("CompanionProcess requires either `binary` or `custom_cmd`")
        cmd = [str(self._binary), "serve"]
        if self._pass_port_flag:
            cmd.extend(["--port", str(self.port)])
        if self._pass_config_flag and self._config_path is not None:
            cmd.extend(["--config", str(self._config_path)])
        cmd.extend(self._extra_args)
        return cmd

    def _spawn(self) -> None:
        cmd = self._build_cmd()
        self._stdout_lines = []
        self._stderr_lines = []
        self._stopped = False
        if os.name == "nt":
            # Avoid Windows CRT pipe-close deadlocks when detached grandchild daemons
            # inherit stdout/stderr handles (bInheritHandles=TRUE).
            self._stdout_file = tempfile.TemporaryFile()
            self._stderr_file = tempfile.TemporaryFile()
            proc = subprocess.Popen(
                cmd,
                stdout=self._stdout_file,
                stderr=self._stderr_file,
                env=self._env,
                cwd=self._cwd,
            )
            self._proc = proc
            with _ACTIVE_COMPANION_LOCK:
                _ACTIVE_COMPANION_PIDS.add(proc.pid)
            return

        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=self._env,
            cwd=self._cwd,
            bufsize=0,
            start_new_session=True,
        )
        self._proc = proc
        with _ACTIVE_COMPANION_LOCK:
            _ACTIVE_COMPANION_PIDS.add(proc.pid)

        def drain(stream: Any, target: list[str]) -> None:
            try:
                while True:
                    line = stream.readline()
                    if not line:
                        break
                    decoded = line.decode("utf-8", errors="replace")
                    with self._lock:
                        target.append(decoded)
            except (OSError, ValueError):
                pass

        self._stdout_thread = threading.Thread(
            target=drain,
            args=(proc.stdout, self._stdout_lines),
            name=f"companion-out-{proc.pid}",
            daemon=True,
        )
        self._stderr_thread = threading.Thread(
            target=drain,
            args=(proc.stderr, self._stderr_lines),
            name=f"companion-err-{proc.pid}",
            daemon=True,
        )
        self._stdout_thread.start()
        self._stderr_thread.start()

    def start(self, wait_for_ready: bool = True) -> CompanionProcess:
        if self._proc is not None:
            return self
        attempts = (
            2
            if self._explicit_port is None and self._custom_cmd is None and self._pass_port_flag
            else 1
        )
        last_exc: Exception | None = None
        for attempt in range(attempts):
            if attempt > 0:
                self.port = find_free_port()
            self._spawn()
            if not wait_for_ready:
                return self
            try:
                self.wait_ready(self._ready_timeout)
                return self
            except CompanionStartError as exc:
                last_exc = exc
                err_lower = str(exc).lower()
                self.stop()
                if attempt + 1 < attempts and _is_addr_in_use_text(err_lower):
                    continue
                raise
            except BaseException:
                self.stop()
                raise
        assert last_exc is not None
        raise last_exc

    def wait_ready(self, timeout: float = 10.0) -> None:
        deadline = time.monotonic() + timeout
        last_err = ""
        while time.monotonic() < deadline:
            proc = self._proc
            if proc is None:
                raise CompanionStartError("Companion process was not started")
            rc = proc.poll()
            if rc is not None:
                # Let reader threads flush remaining output briefly.
                time.sleep(0.02)
                raise CompanionStartError(
                    f"Companion process exited prematurely with code {rc}\n"
                    f"stdout:\n{self.stdout_text}\nstderr:\n{self.stderr_text}"
                )
            try:
                resp = http_raw_request("127.0.0.1", self.port, "GET", self._ready_path, timeout=0.5)
                if resp.status == 200:
                    return
                last_err = f"HTTP {resp.status}: {resp.text[:200]}"
            except OSError as exc:
                last_err = str(exc)
            time.sleep(0.015)

        raise CompanionStartError(
            f"Companion process did not become ready on 127.0.0.1:{self.port}{self._ready_path} "
            f"within {timeout:.1f}s (last error: {last_err})\n"
            f"stdout:\n{self.stdout_text}\nstderr:\n{self.stderr_text}"
        )

    def stop(self) -> int | None:
        if self._stopped:
            return self.returncode
        self._stopped = True
        proc = self._proc
        if proc is None:
            return None

        if proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError, OSError, AttributeError):
                try:
                    proc.terminate()
                except OSError:
                    pass
            try:
                proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError, OSError, AttributeError):
                    try:
                        proc.kill()
                    except OSError:
                        pass
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass

        for thread in (self._stdout_thread, self._stderr_thread):
            if thread is not None and thread.is_alive():
                thread.join(timeout=2.0)
        for pipe in (proc.stdout, proc.stderr):
            if pipe is not None:
                try:
                    pipe.close()
                except OSError:
                    pass
        with self._lock:
            if self._stdout_file is not None:
                with contextlib.suppress(OSError, ValueError):
                    self._stdout_file.flush()
                    self._stdout_file.seek(0)
                    self._stdout_lines = [self._stdout_file.read().decode("utf-8", errors="replace")]
                with contextlib.suppress(OSError):
                    self._stdout_file.close()
                self._stdout_file = None
            if self._stderr_file is not None:
                with contextlib.suppress(OSError, ValueError):
                    self._stderr_file.flush()
                    self._stderr_file.seek(0)
                    self._stderr_lines = [self._stderr_file.read().decode("utf-8", errors="replace")]
                with contextlib.suppress(OSError):
                    self._stderr_file.close()
                self._stderr_file = None

        with _ACTIVE_COMPANION_LOCK:
            _ACTIVE_COMPANION_PIDS.discard(proc.pid)
        return proc.returncode

    def __enter__(self) -> CompanionProcess:
        return self.start()

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.stop()


class _ConnectProxyTcpServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
    request_queue_size = 128


class MockConnectProxy:
    """Loopback HTTP CONNECT proxy that records requested targets and returns 502 Bad Gateway."""

    def __init__(self, host: str = "127.0.0.1", port: int = 0) -> None:
        self.host = host
        self._cond = threading.Condition()
        self._close_lock = threading.Lock()
        self._connect_targets: list[str] = []
        self._captured_connects: list[dict[str, Any]] = []
        self._closed = False
        self._server_closed = False

        parent = self

        class _Handler(socketserver.BaseRequestHandler):
            def handle(self) -> None:
                sock = self.request
                sock.settimeout(3.0)
                buf = bytearray()
                try:
                    while b"\r\n\r\n" not in buf and len(buf) < 65536:
                        chunk = sock.recv(4096)
                        if not chunk:
                            break
                        buf.extend(chunk)
                except OSError:
                    return

                head_bytes = bytes(buf).split(b"\r\n\r\n", 1)[0]
                lines = head_bytes.decode("iso-8859-1", errors="replace").split("\r\n")
                if lines and lines[0].strip():
                    parts = lines[0].strip().split()
                    if len(parts) >= 2 and parts[0].upper() == "CONNECT":
                        target = parts[1]
                        version = parts[2] if len(parts) >= 3 else "HTTP/1.1"
                        raw_headers: list[tuple[str, str]] = []
                        headers: dict[str, str] = {}
                        for hline in lines[1:]:
                            if ":" in hline:
                                k, v = hline.split(":", 1)
                                key = k.strip()
                                val = v.strip()
                                raw_headers.append((key, val))
                                headers[key.lower()] = val
                        with parent._cond:
                            parent._connect_targets.append(target)
                            parent._captured_connects.append(
                                {
                                    "method": parts[0].upper(),
                                    "target": target,
                                    "version": version,
                                    "headers": headers,
                                    "raw_headers": raw_headers,
                                }
                            )
                            parent._cond.notify_all()
                try:
                    sock.sendall(
                        b"HTTP/1.1 502 Bad Gateway\r\n"
                        b"Content-Length: 0\r\n"
                        b"Connection: close\r\n"
                        b"\r\n"
                    )
                except OSError:
                    pass

        self._server = _ConnectProxyTcpServer((host, port), _Handler)
        self.port = int(self._server.server_address[1])
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            kwargs={"poll_interval": 0.01},
            daemon=True,
        )
        self._thread.start()

    @property
    def proxy_url(self) -> str:
        return f"http://{self.host}:{self.port}"

    @property
    def connect_targets(self) -> list[str]:
        with self._cond:
            return list(self._connect_targets)

    @property
    def captured_connects(self) -> list[dict[str, Any]]:
        with self._cond:
            return list(self._captured_connects)

    def clear_targets(self) -> None:
        with self._cond:
            self._connect_targets.clear()
            self._captured_connects.clear()

    def wait_for_connects(self, count: int, timeout: float = 5.0) -> list[str]:
        deadline = time.monotonic() + timeout
        with self._cond:
            while not self._closed and len(self._connect_targets) < count:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                self._cond.wait(timeout=remaining)
            return list(self._connect_targets)

    def close(self) -> None:
        with self._cond:
            self._closed = True
            self._cond.notify_all()
        with self._close_lock:
            if self._server_closed:
                return
            self._server_closed = True
            try:
                self._server.shutdown()
            except OSError:
                pass
            try:
                self._server.server_close()
            except OSError:
                pass
            if self._thread.is_alive():
                self._thread.join(timeout=2.0)

    def __enter__(self) -> MockConnectProxy:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()
