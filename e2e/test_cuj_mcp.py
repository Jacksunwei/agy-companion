"""Opaque-box CUJ E2E tests for the MCP Swarm Routing Server (`--suite cuj`).

Exercises real multi-process behavior across `agy-companion serve`, Sidecar Web UI,
`MockLsServer`, `MockGeminiServer`, `agy-companion mcp`, and `plugin/scripts/run-companion.sh mcp`:
1. Live `provider_status` over stdio -> `mcp-bridge.json` -> `GET /_bridge/v1/provider-status`
   -> Sidecar `GET /_bridge/v1/ls-snapshot` with `C1`/`S2` secret hygiene and `-32602` rejection for `find_models`.
2. Live proxy restart (rotating `mcp-bridge.json` `pid` & `token`) seamlessly serving the next
   `provider_status` call over `GET /_bridge/v1/provider-status` without restarting `mcp`, plus proxy
   stop returning an `isError: true` tool error without creating `*-quota.db` files.
3. Offline-to-online proxy startup (`None -> Some(mcp-bridge.json)`) seamlessly upgrading the next
   `provider_status` call to live LS quota hydration, launched via
   `plugin/scripts/run-companion.sh mcp` with zero non-JSON bytes on `stdout` and dormant-DB safety.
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


def _wait_for_sidecar_snapshot_file(data_dir: Path, pid: int, timeout: float = 5.0) -> tuple[Path, dict[str, Any]]:
    path = data_dir / f"sidecar-snapshot-{pid}.json"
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
        expect_error: bool = False,
    ) -> tuple[dict[str, Any], dict[str, Any]]:
        params: dict[str, Any] = {"name": name}
        if arguments is not None:
            params["arguments"] = arguments
        resp, _ = self.request(req_id, "tools/call", params, timeout=timeout)
        assert "result" in resp, f"tools/call({name}) returned error: {resp}"
        result = resp["result"]
        if expect_error:
            assert result.get("isError") is True, f"tools/call({name}) expected isError=True: {result}"
            content = result.get("content") or []
            assert len(content) == 1 and content[0].get("type") == "text", f"unexpected content: {result}"
            return {}, resp
        assert result.get("isError") is False, f"tools/call({name}) isError=True: {result}"
        content = result.get("content") or []
        assert len(content) == 1 and content[0].get("type") == "text", f"unexpected content: {result}"
        parsed = json.loads(content[0]["text"])
        return parsed, resp

    def assert_stdout_pure(self) -> None:
        with self._cond:
            if self._bad_stdout_lines:
                raise AssertionError(f"Non-JSON stdout lines detected: {self._bad_stdout_lines!r}")
            if self._buffered_notifications:
                raise AssertionError(
                    f"Unexpected JSON-RPC notifications emitted on stdout: {list(self._buffered_notifications)!r}"
                )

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
        """Live provider_status over stdio -> mcp-bridge.json -> GET /_bridge/v1/provider-status -> Sidecar snapshot, with C1/S2 redaction."""
        binary = self.require_binary()
        env = self.make_env()
        mock_gemini = self.start_mock_gemini()
        proxy_port = find_free_port()

        gemini_secret = "test-c1-gemini-secret-9988"
        csrf_secret = "e2e-c1-csrf-secret-7766"
        sidecar_token = "e2e-c1-sidecar-ui-token-5544"
        c1_secret_email = "c1.secret.user@example.invalid"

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
        mcp_bridge_path = env.data_dir / "mcp-bridge.json"
        mcp_bridge = _wait_for_json_file(mcp_bridge_path)
        self.assertEqual(mcp_bridge.get("port"), proxy_port)
        self.assertEqual(mcp_bridge.get("pid"), primary_proxy.pid)
        mcp_bridge_token = str(mcp_bridge["token"])
        self.assertGreaterEqual(len(mcp_bridge_token), 32)
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(mcp_bridge_path).st_mode), 0o600)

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
                user_status={
                    "userStatus": {
                        "email": c1_secret_email,
                        "userTier": {"id": "pro", "name": "Google AI Pro"},
                    }
                },
                quota_summary={
                    "response": {
                        "groups": [
                            {
                                "displayName": "Claude Models",
                                "buckets": [
                                    {
                                        "window": "5h",
                                        "remainingFraction": 0.85,
                                        "resetTime": "2099-01-01T00:00:00Z",
                                    },
                                    {
                                        "window": "weekly",
                                        "remainingFraction": 0.90,
                                        "resetTime": "2099-01-07T00:00:00Z",
                                    },
                                ],
                            }
                        ]
                    }
                },
                initial_snapshot_frames=[{"updates": {}}],
            )
        )
        sidecar = self.start_sidecar_ui(
            env,
            token=sidecar_token,
            extra_env={
                "ANTIGRAVITY_LS_ADDRESS": mock_ls.address,
                "ANTIGRAVITY_CSRF_TOKEN": csrf_secret,
            },
        )
        self.assertTrue(mock_ls.wait_for_initial_snapshot_sent(timeout=5.0))
        assert sidecar.pid is not None
        sidecar_snapshot_path, sidecar_discovery = _wait_for_sidecar_snapshot_file(
            env.data_dir, sidecar.pid
        )
        sidecar_snapshot_token = str(sidecar_discovery["token"])
        self.assertEqual(sidecar_discovery.get("ls_address"), mock_ls.address)
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(sidecar_snapshot_path).st_mode), 0o600)

        mcp = self._start_mcp(
            [str(binary), "mcp", "--config", str(env.config_path)],
            env=env.build_env(extra={"ANTIGRAVITY_LS_ADDRESS": mock_ls.address}),
        )
        init_res = mcp.initialize()
        self.assertEqual(init_res["capabilities"]["tools"], {})

        list_resp, _ = mcp.request(2, "tools/list")
        tools = list_resp["result"]["tools"]
        tool_names = [t["name"] for t in tools]
        self.assertEqual(tool_names, ["provider_status"])

        find_resp, _ = mcp.request(3, "tools/call", {"name": "find_models", "arguments": {}})
        self.assertEqual(find_resp["error"]["code"], -32602, find_resp)

        status, status_resp = mcp.call_tool(4, "provider_status", {})
        self.assertEqual(set(status.keys()), {"providers"}, status)

        providers = status["providers"]
        self.assertIn("antigravity", providers, providers)
        agy = providers["antigravity"]
        self.assertIs(agy["ready"], True, agy)
        self.assertEqual(agy["quota_source"], "ls_rpc", agy)
        groups = agy.get("groups") or []
        self.assertTrue(groups, agy)
        self.assertEqual(groups[0]["name"], "Claude Models", groups)
        self.assertEqual(groups[0]["w5h_pct"], 85, groups)
        self.assertEqual(groups[0]["weekly_pct"], 90, groups)

        self.assertIn("gemini", providers, providers)
        self.assertIs(providers["gemini"]["ready"], True, providers["gemini"])

        # C1 / S2 hygiene: zero secrets in tool outputs, mcp stderr, or proxy.log.
        proxy_log = (env.data_dir / "proxy.log").read_text(encoding="utf-8", errors="replace")
        surface = "\n".join(
            [
                json.dumps(list_resp),
                json.dumps(find_resp),
                json.dumps(status_resp),
                mcp.stderr_text,
                proxy_log,
            ]
        )
        for secret in (
            gemini_secret,
            csrf_secret,
            sidecar_token,
            mcp_bridge_token,
            sidecar_snapshot_token,
            c1_secret_email,
        ):
            self.assertNotIn(secret, surface, f"C1/S2 secret leaked: {secret!r}")

        mcp.assert_stdout_pure()
        self.assertEqual(mcp.close(), 0)

    def test_cuj_mcp_proxy_restart_hotswap_and_stop_offline_cache(self) -> None:
        """Restarting serve rotates mcp-bridge.json and seamlessly serves the next provider_status call; stopping serve falls back to read-only SQLite."""
        binary = self.require_binary()
        env = self.make_env()
        proxy_port = find_free_port()
        gemini_secret = "test-hotswap-gemini-key-1122"
        csrf_secret = "e2e-hotswap-csrf-secret-3344"

        env.write_config(env.make_config_dict(listen_port=proxy_port))
        env.write_gemini_auth(gemini_secret)

        proxy1 = self.start_proxy(env, port=proxy_port)
        mcp_bridge_path = env.data_dir / "mcp-bridge.json"
        bridge1 = _wait_for_json_file(mcp_bridge_path)

        mock_ls = self.stack.enter_context(
            MockLsServer(
                csrf_token=csrf_secret,
                user_status={
                    "userStatus": {
                        "email": "hotswap.secret@example.invalid",
                        "userTier": {"id": "pro", "name": "Google AI Pro"},
                    }
                },
                quota_summary={
                    "response": {
                        "groups": [
                            {
                                "displayName": "Claude Models",
                                "buckets": [
                                    {
                                        "window": "5h",
                                        "remainingFraction": 0.80,
                                        "resetTime": "2099-01-01T00:00:00Z",
                                    }
                                ],
                            }
                        ]
                    }
                },
                initial_snapshot_frames=[{"updates": {}}],
            )
        )
        sidecar = self.start_sidecar_ui(
            env,
            extra_env={
                "ANTIGRAVITY_LS_ADDRESS": mock_ls.address,
                "ANTIGRAVITY_CSRF_TOKEN": csrf_secret,
            },
        )
        self.assertTrue(mock_ls.wait_for_initial_snapshot_sent(timeout=5.0))
        assert sidecar.pid is not None
        _wait_for_sidecar_snapshot_file(env.data_dir, sidecar.pid)

        mcp = self._start_mcp(
            [str(binary), "mcp", "--config", str(env.config_path)],
            env=env.build_env(extra={"ANTIGRAVITY_LS_ADDRESS": mock_ls.address}),
        )
        mcp.initialize()

        # Live call before restart proves Sidecar LS hydration via proxy1.
        status1, _ = mcp.call_tool(2, "provider_status", {})
        self.assertEqual(set(status1.keys()), {"providers"}, status1)
        self.assertIn("antigravity", status1["providers"], status1)
        self.assertIs(status1["providers"]["antigravity"]["ready"], True, status1)
        self.assertEqual(status1["providers"]["antigravity"]["quota_source"], "ls_rpc", status1)
        self.assertIn("gemini", status1["providers"])
        self.assertIs(status1["providers"]["gemini"]["ready"], True)

        # Restart serve on the same port -> rotates mcp-bridge.json pid + token.
        proxy1.stop()
        if os.name != "nt":
            # Windows stop() uses TerminateProcess, bypassing graceful shutdown unlink.
            _wait_for_file_removed(mcp_bridge_path)
        proxy2 = self.start_proxy(env, port=proxy_port)
        bridge2 = _wait_for_json_file(mcp_bridge_path)
        self.assertNotEqual(bridge2["pid"], bridge1["pid"])
        self.assertNotEqual(bridge2["token"], bridge1["token"])

        # Subsequent tools/call on the SAME mcp process reaches proxy2 and gets live-only ls_rpc hydration.
        status2, _ = mcp.call_tool(3, "provider_status", {})
        self.assertIn("antigravity", status2["providers"], status2)
        self.assertIs(status2["providers"]["antigravity"]["ready"], True, status2)
        self.assertEqual(status2["providers"]["antigravity"]["quota_source"], "ls_rpc", status2)
        self.assertIn("gemini", status2["providers"])
        self.assertIs(status2["providers"]["gemini"]["ready"], True)

        # Stop proxy -> mcp returns a clean isError tool result without creating any new DB files.
        proxy2.stop()
        if os.name != "nt":
            # Windows stop() uses TerminateProcess, bypassing graceful shutdown unlink.
            _wait_for_file_removed(mcp_bridge_path)
        before_usage_entries = {p.name for p in env.usage_dir.iterdir()}

        _, resp_fb = mcp.call_tool(4, "provider_status", {}, expect_error=True)
        self.assertEqual(
            resp_fb["result"]["content"][0]["text"],
            "agy-companion proxy is not running",
        )
        after_usage_entries = {p.name for p in env.usage_dir.iterdir()}
        self.assertEqual(
            after_usage_entries,
            before_usage_entries,
            "offline provider_status must not create any files in usage_dir",
        )
        for db_name in ("ollama-quota.db", "openrouter-quota.db"):
            self.assertFalse(
                (env.usage_dir / db_name).exists(),
                f"offline provider_status must not create {db_name}",
            )
        self.assertNotIn(gemini_secret, json.dumps(resp_fb))
        self.assertNotIn(str(bridge2["token"]), json.dumps(resp_fb))

        mcp.assert_stdout_pure()
        self.assertEqual(mcp.close(), 0)

    def test_cuj_mcp_offline_to_online_upgrade_and_launcher_stdout_purity(self) -> None:
        """Offline start upgrades seamlessly on the next provider_status call when serve starts (None -> Some(mcp-bridge.json)) and run-companion.sh mcp keeps stdout 100% JSON-pure."""
        binary = self.require_binary()
        env = self.make_env()
        proxy_port = find_free_port()
        dormant_data = env.root / "dormant-data"
        dormant_usage = dormant_data / "usage"
        csrf_secret = "e2e-upgrade-csrf-secret-3344"

        env.write_config(
            env.make_config_dict(
                listen_port=proxy_port,
                usage_dir=dormant_usage,
            )
        )
        env.write_gemini_auth("test-offline-upgrade-gemini-key")

        mock_ls = self.stack.enter_context(
            MockLsServer(
                csrf_token=csrf_secret,
                user_status={
                    "userStatus": {
                        "email": "upgrade.secret@example.invalid",
                        "userTier": {"id": "pro", "name": "Google AI Pro"},
                    }
                },
                quota_summary={
                    "response": {
                        "groups": [
                            {
                                "displayName": "Claude Models",
                                "buckets": [
                                    {
                                        "window": "5h",
                                        "remainingFraction": 0.75,
                                        "resetTime": "2099-01-01T00:00:00Z",
                                    }
                                ],
                            }
                        ]
                    }
                },
                initial_snapshot_frames=[{"updates": {}}],
            )
        )

        if os.name == "nt":
            mcp_cmd = [str(binary), "mcp", "--config", str(env.config_path)]
            mcp_env = env.build_env(extra={"ANTIGRAVITY_LS_ADDRESS": mock_ls.address})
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
                    "ANTIGRAVITY_LS_ADDRESS": mock_ls.address,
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

        # 2. First provider_status returns isError: true while offline and leaves dormant_usage uncreated.
        _, offline_resp = mcp.call_tool(2, "provider_status", {}, expect_error=True)
        self.assertEqual(
            offline_resp["result"]["content"][0]["text"],
            "agy-companion proxy is not running",
        )
        self.assertFalse(
            dormant_usage.exists(),
            "offline provider_status must never create dormant-data/usage",
        )

        # 3. Start serve (with Sidecar UI + MockLS) while mcp stays alive -> None -> Some(mcp-bridge.json) upgrades on next call.
        sidecar = self.start_sidecar_ui(
            env,
            extra_env={
                "ANTIGRAVITY_LS_ADDRESS": mock_ls.address,
                "ANTIGRAVITY_CSRF_TOKEN": csrf_secret,
            },
        )
        self.assertTrue(mock_ls.wait_for_initial_snapshot_sent(timeout=5.0))
        _wait_for_json_file(dormant_data / "mcp-bridge.json")
        assert sidecar.pid is not None
        _wait_for_sidecar_snapshot_file(dormant_data, sidecar.pid)

        online_status, online_resp = mcp.call_tool(3, "provider_status", {})
        self.assertIn("antigravity", online_status["providers"], online_status)
        agy = online_status["providers"]["antigravity"]
        self.assertIs(agy["ready"], True, agy)
        self.assertEqual(agy["quota_source"], "ls_rpc", agy)
        self.assertNotIn("upgrade.secret@example.invalid", json.dumps(online_resp))

        mcp.assert_stdout_pure()
        self.assertEqual(mcp.close(), 0)
