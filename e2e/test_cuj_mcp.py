"""Opaque-box CUJ E2E tests for the MCP Swarm Routing Server (`--suite cuj`).

Exercises real multi-process behavior across `agy-companion serve`, Sidecar Web UI,
`MockLsServer`, `MockGeminiServer`, `agy-companion mcp`, and `plugin/scripts/run-companion.sh mcp`:
1. Live `provider_status` & `find_models` over stdio -> `bridge-ro.json` -> `POST /_bridge/v1/mcp`
   -> Sidecar `GET /_ro/v1/ls-snapshot` with `C1`/`S2` secret hygiene and synthetic-1.0 stripping.
2. Live proxy restart (rotating `bridge-ro.json` `pid` & `ro_token`) emitting
   `notifications/tools/list_changed` without restarting `mcp`, plus proxy stop falling back
   cleanly to `ro_sqlite_fallback` (`dispatch.issue == "proxy_offline"`).
3. Offline-to-online proxy startup (`None -> Some(bridge-ro.json)`) emitting
   `notifications/tools/list_changed` and upgrading to live bridge, launched via
   `plugin/scripts/run-companion.sh mcp` with zero non-JSON bytes on `stdout`.
"""

from __future__ import annotations

import collections
import contextlib
import json
import os
import shutil
import signal
import stat
import subprocess
import threading
import time
from pathlib import Path
from typing import Any

from harness import E2ETestCase, find_free_port
from mock_ls import MockLsServer


def _copy_isolated_run_companion(repo_root: Path, dest_plugin_dir: Path) -> Path:
    src_script = repo_root / "plugin" / "scripts" / "run-companion.sh"
    src_pj = repo_root / "plugin" / "plugin.json"
    scripts_dir = dest_plugin_dir / "scripts"
    scripts_dir.mkdir(parents=True, exist_ok=True)
    dst_script = scripts_dir / "run-companion.sh"
    shutil.copy2(src_script, dst_script)
    os.chmod(dst_script, 0o755)
    shutil.copy2(src_pj, dest_plugin_dir / "plugin.json")
    return dst_script


def _wait_for_json_file(path: Path, timeout: float = 5.0) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if path.is_file() and not path.is_symlink():
            try:
                data = json.loads(path.read_text(encoding="utf-8"))
                if isinstance(data, dict):
                    return data
            except (OSError, json.JSONDecodeError):
                pass
        time.sleep(0.02)
    raise AssertionError(f"Timed out waiting for JSON file {path} after {timeout}s")


def _wait_for_sidecar_ro_file(data_dir: Path, pid: int, timeout: float = 5.0) -> tuple[Path, dict[str, Any]]:
    path = data_dir / f"sidecar-ro-{pid}.json"
    return path, _wait_for_json_file(path, timeout=timeout)


def _wait_for_file_removed(path: Path, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not path.exists():
            return
        time.sleep(0.02)
    raise AssertionError(f"Timed out waiting for {path} to be removed after {timeout}s")


class _McpStdioClient:
    """Managed JSON-RPC 2.0 stdio client for `agy-companion mcp`."""

    def __init__(self, cmd: list[str], *, env: dict[str, str], cwd: Path | None = None) -> None:
        self.cmd = list(cmd)
        self.env = dict(env)
        self.cwd = str(cwd) if cwd is not None else None
        self._proc: subprocess.Popen[bytes] | None = None
        self._cond = threading.Condition()
        self._frames: collections.deque[dict[str, Any]] = collections.deque()
        self._buffered_notifications: collections.deque[dict[str, Any]] = collections.deque()
        self._bad_stdout_lines: list[str] = []
        self._stdout_eof = False
        self._stderr_chunks: list[bytes] = []
        self._stdout_thread: threading.Thread | None = None
        self._stderr_thread: threading.Thread | None = None
        self._closed = False

    @property
    def stderr_text(self) -> str:
        with self._cond:
            chunks = list(self._stderr_chunks)
        return b"".join(chunks).decode("utf-8", errors="replace")

    def start(self) -> _McpStdioClient:
        kwargs: dict[str, Any] = {
            "stdin": subprocess.PIPE,
            "stdout": subprocess.PIPE,
            "stderr": subprocess.PIPE,
            "env": self.env,
            "bufsize": 0,
        }
        if self.cwd is not None:
            kwargs["cwd"] = self.cwd
        if os.name != "nt":
            kwargs["start_new_session"] = True
        self._proc = subprocess.Popen(self.cmd, **kwargs)
        stdout = self._proc.stdout
        stderr = self._proc.stderr
        assert stdout is not None and stderr is not None

        def _drain_stdout() -> None:
            try:
                while True:
                    raw_line = stdout.readline()
                    if not raw_line:
                        break
                    text = raw_line.decode("utf-8", errors="replace").rstrip("\r\n")
                    if not text:
                        continue
                    try:
                        parsed = json.loads(text)
                    except json.JSONDecodeError:
                        with self._cond:
                            self._bad_stdout_lines.append(text)
                            self._cond.notify_all()
                        continue
                    if not isinstance(parsed, dict):
                        with self._cond:
                            self._bad_stdout_lines.append(text)
                            self._cond.notify_all()
                        continue
                    with self._cond:
                        self._frames.append(parsed)
                        self._cond.notify_all()
            except (OSError, ValueError):
                pass
            finally:
                with self._cond:
                    self._stdout_eof = True
                    self._cond.notify_all()

        def _drain_stderr() -> None:
            try:
                while True:
                    chunk = stderr.read(4096)
                    if not chunk:
                        break
                    with self._cond:
                        self._stderr_chunks.append(chunk)
            except (OSError, ValueError):
                pass

        self._stdout_thread = threading.Thread(target=_drain_stdout, daemon=True)
        self._stderr_thread = threading.Thread(target=_drain_stderr, daemon=True)
        self._stdout_thread.start()
        self._stderr_thread.start()
        return self

    def send(self, payload: dict[str, Any]) -> None:
        proc = self._proc
        assert proc is not None and proc.stdin is not None
        line = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
        proc.stdin.write(line)
        proc.stdin.flush()

    def _pop_next_frame(self, timeout: float) -> dict[str, Any]:
        deadline = time.monotonic() + timeout
        with self._cond:
            while True:
                if self._bad_stdout_lines:
                    raise AssertionError(
                        f"Non-JSON output observed on mcp stdout: {self._bad_stdout_lines!r}\n"
                        f"stderr:\n{self.stderr_text}"
                    )
                if self._frames:
                    return self._frames.popleft()
                if self._stdout_eof:
                    raise AssertionError(
                        f"Unexpected EOF on mcp stdout\nstderr:\n{self.stderr_text}"
                    )
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError(
                        f"Timed out waiting for JSON-RPC frame after {timeout}s\nstderr:\n{self.stderr_text}"
                    )
                self._cond.wait(timeout=remaining)

    def request(
        self,
        req_id: int,
        method: str,
        params: dict[str, Any] | None = None,
        *,
        timeout: float = 6.0,
    ) -> tuple[dict[str, Any], list[dict[str, Any]]]:
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            payload["params"] = params
        self.send(payload)

        deadline = time.monotonic() + timeout
        seen_notifications: list[dict[str, Any]] = []
        while True:
            remaining = max(0.05, deadline - time.monotonic())
            frame = self._pop_next_frame(remaining)
            if "id" not in frame:
                seen_notifications.append(frame)
                with self._cond:
                    self._buffered_notifications.append(frame)
                continue
            if frame.get("id") == req_id:
                return frame, seen_notifications
            raise AssertionError(f"Unexpected JSON-RPC response id={frame.get('id')!r} (expected {req_id})")

    def initialize(self, *, timeout: float = 5.0) -> dict[str, Any]:
        resp, _ = self.request(
            1,
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "e2e-cuj-mcp", "version": "1.0"},
            },
            timeout=timeout,
        )
        assert "result" in resp, f"initialize failed: {resp}"
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        return resp["result"]

    def call_tool(
        self,
        req_id: int,
        name: str,
        arguments: dict[str, Any] | None = None,
        *,
        timeout: float = 6.0,
    ) -> tuple[dict[str, Any], dict[str, Any]]:
        params: dict[str, Any] = {"name": name}
        if arguments is not None:
            params["arguments"] = arguments
        resp, _ = self.request(req_id, "tools/call", params, timeout=timeout)
        assert "result" in resp, f"tools/call({name}) returned error: {resp}"
        result = resp["result"]
        assert result.get("isError") is False, f"tools/call({name}) isError=True: {result}"
        content = result.get("content") or []
        assert len(content) == 1 and content[0].get("type") == "text", f"unexpected content: {result}"
        parsed = json.loads(content[0]["text"])
        return parsed, resp

    def wait_for_notification(self, method: str, *, timeout: float = 5.0) -> dict[str, Any]:
        deadline = time.monotonic() + timeout
        with self._cond:
            for idx, item in enumerate(self._buffered_notifications):
                if item.get("method") == method:
                    del self._buffered_notifications[idx]
                    return item
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"Timed out waiting for notification {method!r} after {timeout}s\nstderr:\n{self.stderr_text}"
                )
            frame = self._pop_next_frame(remaining)
            if "id" not in frame and frame.get("method") == method:
                return frame
            if "id" not in frame:
                with self._cond:
                    self._buffered_notifications.append(frame)

    def assert_stdout_pure(self) -> None:
        with self._cond:
            if self._bad_stdout_lines:
                raise AssertionError(f"Non-JSON stdout lines detected: {self._bad_stdout_lines!r}")

    def close(self) -> int | None:
        if self._closed:
            return self._proc.returncode if self._proc is not None else None
        self._closed = True
        proc = self._proc
        rc: int | None = None
        if proc is not None:
            if proc.stdin is not None:
                with contextlib.suppress(OSError, BrokenPipeError):
                    proc.stdin.close()
            try:
                rc = proc.wait(timeout=2.5)
            except subprocess.TimeoutExpired:
                if os.name != "nt":
                    with contextlib.suppress(OSError):
                        os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
                with contextlib.suppress(OSError):
                    proc.terminate()
                try:
                    rc = proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    if os.name != "nt":
                        with contextlib.suppress(OSError):
                            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                    with contextlib.suppress(OSError):
                        proc.kill()
                    with contextlib.suppress(subprocess.TimeoutExpired):
                        rc = proc.wait(timeout=1.5)
        for t in (self._stdout_thread, self._stderr_thread):
            if t is not None and t.is_alive():
                t.join(timeout=1.0)
        if proc is not None:
            for p in (proc.stdout, proc.stderr):
                if p is not None:
                    with contextlib.suppress(OSError):
                        p.close()
        return rc

    def __enter__(self) -> _McpStdioClient:
        return self.start()

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()


class TestCujMcp(E2ETestCase):
    SUITE = "cuj"
    FEATURE = "MCP"

    def _start_mcp(
        self,
        cmd: list[str],
        *,
        env: dict[str, str],
        cwd: Path | None = None,
    ) -> _McpStdioClient:
        return self.stack.enter_context(_McpStdioClient(cmd, env=env, cwd=cwd))

    def test_cuj_mcp_live_bridge_sidecar_ls_hydration_and_c1_hygiene(self) -> None:
        """Live provider_status & find_models over stdio -> bridge-ro.json -> /_bridge/v1/mcp -> Sidecar snapshot, with C1/S2 redaction."""
        binary = self.require_binary()
        env = self.make_env()
        mock_gemini = self.start_mock_gemini()
        proxy_port = find_free_port()

        gemini_secret = "test-c1-gemini-secret-9988"
        csrf_secret = "e2e-c1-csrf-secret-7766"
        sidecar_token = "e2e-c1-sidecar-ui-token-5544"

        env.write_config(
            env.make_config_dict(
                listen_port=proxy_port,
                base_url=mock_gemini.base_url,
                default_model="gemini-4-hydrogen",
                enabled_models=["gemini-4-hydrogen"],
            )
        )
        env.write_gemini_auth(gemini_secret)

        primary_proxy = self.start_proxy(env, port=proxy_port)
        bridge_ro_path = env.data_dir / "bridge-ro.json"
        bridge_ro = _wait_for_json_file(bridge_ro_path)
        self.assertEqual(bridge_ro.get("port"), proxy_port)
        self.assertEqual(bridge_ro.get("pid"), primary_proxy.pid)
        bridge_ro_token = str(bridge_ro["ro_token"])
        self.assertGreaterEqual(len(bridge_ro_token), 32)
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(bridge_ro_path).st_mode), 0o600)

        mock_ls = self.stack.enter_context(
            MockLsServer(
                csrf_token=csrf_secret,
                model_configs=[
                    {
                        "label": "Claude Opus 5.5 (High)",
                        "modelOrAlias": {"model": "MODEL_PLACEHOLDER_M501"},
                        "provider": "MODEL_PROVIDER_ANTHROPIC",
                        "modelId": "claude-opus-5-5-high",
                        "quotaInfo": {"remainingFraction": 0.85},
                    },
                    {
                        "label": "Gemini 4 Hydrogen (Medium)",
                        "modelOrAlias": {"model": "MODEL_PLACEHOLDER_M335"},
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelUrl": "gemini-api://gemini--gemini-4-hydrogen~emedium",
                        "modelId": "companion/gemini--gemini-4-hydrogen~emedium",
                        "quotaInfo": {"remainingFraction": 1.0},
                    },
                ],
                initial_snapshot_frames=[{"updates": {}}],
            )
        )
        sidecar = self.start_sidecar_ui(
            env,
            token=sidecar_token,
            extra_env={
                "ANTIGRAVITY_LS_ADDRESS": mock_ls.address,
                "ANTIGRAVITY_CSRF_TOKEN": csrf_secret,
                "AGY_COMPANION_HOOK_ACTIVE": "1",
            },
        )
        self.assertTrue(mock_ls.wait_for_initial_snapshot_sent(timeout=5.0))
        assert sidecar.pid is not None
        sidecar_ro_path, sidecar_ro = _wait_for_sidecar_ro_file(env.data_dir, sidecar.pid)
        sidecar_ro_token = str(sidecar_ro["ro_token"])
        self.assertEqual(sidecar_ro.get("ls_address"), mock_ls.address)
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(sidecar_ro_path).st_mode), 0o600)

        mcp = self._start_mcp(
            [str(binary), "mcp", "--config", str(env.config_path)],
            env=env.build_env(
                extra={
                    "ANTIGRAVITY_LS_ADDRESS": mock_ls.address,
                    "AGY_COMPANION_HOOK_ACTIVE": "1",
                }
            ),
        )
        init_res = mcp.initialize()
        self.assertEqual(init_res["capabilities"]["tools"]["listChanged"], True)

        list_resp, _ = mcp.request(2, "tools/list")
        tools = list_resp["result"]["tools"]
        tool_names = [t["name"] for t in tools]
        self.assertEqual(tool_names, ["provider_status", "find_models"])

        status, status_resp = mcp.call_tool(3, "provider_status", {})
        dispatch = status["dispatch"]
        self.assertEqual(dispatch["mode"], "desktop_ls", status)
        self.assertIs(dispatch["ls_hydrated"], True, status)
        self.assertIs(dispatch["hybrid_active"], True, status)
        self.assertIs(dispatch["proxy_reachable"], True, status)
        self.assertIsNone(dispatch["issue"], status)

        providers = status["providers"]
        self.assertIn("gemini", providers)
        self.assertIs(providers["gemini"]["ready"], True)

        variants = status["variants"]
        gemini_hydrated = [
            v
            for v in variants
            if v.get("provider") == "gemini"
            and v.get("routing_slug") == "gemini--gemini-4-hydrogen~emedium"
            and v.get("invoke_subagent_model") == "Gemini 4 Hydrogen (Medium)"
        ]
        self.assertTrue(gemini_hydrated, f"expected hydrated gemini-4-hydrogen variant in {variants}")
        self.assertIs(gemini_hydrated[0]["callable_via_invoke_subagent"], True)
        self.assertIsNone(
            gemini_hydrated[0].get("ls_w5h_pct"),
            "synthetic 1.0 quotaInfo on gemini-api://* must be stripped",
        )
        agy_hydrated = [
            v
            for v in variants
            if v.get("provider") == "antigravity"
            and v.get("invoke_subagent_model") == "Claude Opus 5.5 (High)"
        ]
        self.assertTrue(agy_hydrated, f"expected hydrated antigravity variant in {variants}")
        self.assertEqual(agy_hydrated[0].get("ls_w5h_pct"), 85)

        found, find_resp = mcp.call_tool(
            4,
            "find_models",
            {"provider": "gemini", "query": "hydrogen"},
        )
        self.assertGreaterEqual(found["returned"], 1, found)
        self.assertTrue(
            any(
                v.get("routing_slug") == "gemini--gemini-4-hydrogen~emedium"
                and v.get("invoke_subagent_model") == "Gemini 4 Hydrogen (Medium)"
                for v in found["variants"]
            ),
            found,
        )

        # C1 / S2 hygiene: zero secrets in tool outputs, mcp stderr, or proxy.log.
        proxy_log = (env.data_dir / "proxy.log").read_text(encoding="utf-8", errors="replace")
        surface = "\n".join(
            [
                json.dumps(list_resp),
                json.dumps(status_resp),
                json.dumps(find_resp),
                mcp.stderr_text,
                proxy_log,
            ]
        )
        for secret in (
            gemini_secret,
            csrf_secret,
            sidecar_token,
            bridge_ro_token,
            sidecar_ro_token,
        ):
            self.assertNotIn(secret, surface, f"C1/S2 secret leaked: {secret!r}")

        mcp.assert_stdout_pure()
        self.assertEqual(mcp.close(), 0)

    def test_cuj_mcp_proxy_restart_hotswap_and_stop_ro_sqlite_fallback(self) -> None:
        """Restarting serve rotates bridge-ro.json and emits notifications/tools/list_changed; stopping serve falls back to ro_sqlite_fallback."""
        binary = self.require_binary()
        env = self.make_env()
        proxy_port = find_free_port()
        gemini_secret = "test-hotswap-gemini-key-1122"

        env.write_config(env.make_config_dict(listen_port=proxy_port))
        env.write_gemini_auth(gemini_secret)

        proxy1 = self.start_proxy(env, port=proxy_port)
        bridge_ro_path = env.data_dir / "bridge-ro.json"
        ro1 = _wait_for_json_file(bridge_ro_path)

        mcp = self._start_mcp(
            [str(binary), "mcp", "--config", str(env.config_path)],
            env=env.build_env(extra={"AGY_COMPANION_HOOK_ACTIVE": "1"}),
        )
        mcp.initialize()

        # Live CLI-mode call before restart: ls_hydrated == False still returns proxy variants (CUJ 7).
        status1, _ = mcp.call_tool(2, "provider_status", {})
        self.assertEqual(status1["dispatch"]["mode"], "cli_proxy")
        self.assertIs(status1["dispatch"]["proxy_reachable"], True)
        self.assertEqual(status1["dispatch"]["issue"], "ls_not_connected_cli_mode")
        self.assertTrue(
            any(v.get("provider") == "gemini" and v.get("routing_slug") for v in status1["variants"]),
            f"ls_hydrated==false must still return proxy variants: {status1['variants']}",
        )

        # Restart serve on the same port -> rotates bridge-ro.json pid + ro_token -> triggers list_changed.
        proxy1.stop()
        _wait_for_file_removed(bridge_ro_path)
        proxy2 = self.start_proxy(env, port=proxy_port)
        ro2 = _wait_for_json_file(bridge_ro_path)
        self.assertNotEqual(ro2["pid"], ro1["pid"])
        self.assertNotEqual(ro2["ro_token"], ro1["ro_token"])

        notif = mcp.wait_for_notification("notifications/tools/list_changed", timeout=5.0)
        self.assertEqual(notif, {"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})

        # Subsequent tools/call on the SAME mcp process succeeds via the new live bridge.
        found, _ = mcp.call_tool(3, "find_models", {"provider": "gemini"})
        self.assertGreaterEqual(found["returned"], 1, found)

        # Stop proxy -> mcp falls back cleanly to ro_sqlite_fallback.
        proxy2.stop()
        _wait_for_file_removed(bridge_ro_path)

        status_fb, resp_fb = mcp.call_tool(4, "provider_status", {})
        self.assertEqual(status_fb["dispatch"]["mode"], "ro_sqlite_fallback", status_fb)
        self.assertIs(status_fb["dispatch"]["proxy_reachable"], False, status_fb)
        self.assertIs(status_fb["dispatch"]["ls_hydrated"], False, status_fb)
        self.assertEqual(status_fb["dispatch"]["issue"], "proxy_offline", status_fb)
        self.assertIn("gemini", status_fb["providers"])
        self.assertIs(status_fb["providers"]["gemini"]["ready"], True)
        self.assertNotIn(gemini_secret, json.dumps(resp_fb))
        self.assertNotIn(str(ro2["ro_token"]), json.dumps(resp_fb))

        mcp.assert_stdout_pure()
        self.assertEqual(mcp.close(), 0)

    def test_cuj_mcp_offline_to_online_upgrade_and_launcher_stdout_purity(self) -> None:
        """Offline start upgrades seamlessly when serve starts (None -> Some(bridge-ro.json)) and run-companion.sh mcp keeps stdout 100% JSON-pure."""
        binary = self.require_binary()
        env = self.make_env()
        proxy_port = find_free_port()
        env.write_config(env.make_config_dict(listen_port=proxy_port))
        env.write_gemini_auth("test-offline-upgrade-gemini-key")

        if os.name == "nt":
            mcp_cmd = [str(binary), "mcp", "--config", str(env.config_path)]
            mcp_env = env.build_env(extra={"AGY_COMPANION_HOOK_ACTIVE": "1"})
        else:
            # Copy run-companion.sh + plugin.json into an isolated dir (outside repo target/)
            # and pre-populate the versioned XDG cache so Step 3 executes hermetically.
            iso_plugin = env.root / "isolated_plugin"
            launcher = _copy_isolated_run_companion(self.repo_root, iso_plugin)
            version = json.loads((iso_plugin / "plugin.json").read_text(encoding="utf-8"))["version"]
            cache_bin_dir = env.data_dir / "bin"
            cache_bin_dir.mkdir(parents=True, exist_ok=True)
            cached_bin = cache_bin_dir / "agy-companion"
            shutil.copy2(binary, cached_bin)
            os.chmod(cached_bin, 0o755)
            (cache_bin_dir / ".version").write_text(f"{version}\n", encoding="utf-8")

            mcp_cmd = ["/bin/bash", str(launcher), "mcp", "--config", str(env.config_path)]
            mcp_env = env.build_env(
                extra={
                    "CLOUD_CODE_URL": f"http://127.0.0.1:{proxy_port}",
                    "GOOGLE_GEMINI_BASE_URL": f"http://127.0.0.1:{proxy_port}",
                    "GEMINI_API_KEY": "agy-companion-local",
                }
            )

        # 1. Start MCP while serve is offline -> 0 non-JSON bytes before initialize.
        mcp = self._start_mcp(mcp_cmd, env=mcp_env)
        init_res = mcp.initialize()
        self.assertEqual(init_res["serverInfo"]["name"], "agy-companion")
        mcp.assert_stdout_pure()

        # 2. First provider_status runs on RO SQLite fallback and preserves hybrid_active from parent env.
        offline_status, _ = mcp.call_tool(2, "provider_status", {})
        self.assertEqual(offline_status["dispatch"]["mode"], "ro_sqlite_fallback", offline_status)
        self.assertEqual(offline_status["dispatch"]["issue"], "proxy_offline", offline_status)
        self.assertIs(offline_status["dispatch"]["hybrid_active"], True, offline_status)

        # 3. Start serve while mcp stays alive -> None -> Some(bridge-ro.json) emits list_changed & upgrades.
        self.start_proxy(env, port=proxy_port)
        _wait_for_json_file(env.data_dir / "bridge-ro.json")

        notif = mcp.wait_for_notification("notifications/tools/list_changed", timeout=5.0)
        self.assertEqual(notif, {"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})

        online_status, _ = mcp.call_tool(3, "provider_status", {})
        self.assertEqual(online_status["dispatch"]["mode"], "cli_proxy", online_status)
        self.assertIs(online_status["dispatch"]["proxy_reachable"], True, online_status)
        self.assertEqual(online_status["dispatch"]["issue"], "ls_not_connected_cli_mode", online_status)

        mcp.assert_stdout_pure()
        self.assertEqual(mcp.close(), 0)
