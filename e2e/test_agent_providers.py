"""Opaque-box E2E acceptance suite for Agent Providers & Sub-Agent MCP (`--suite agent_providers`).

Covers Milestone M4 end-to-end against the compiled `agy-companion` binary in
isolated temporary `$HOME` / `$XDG_CONFIG_HOME` / `$XDG_DATA_HOME` environments
with fake `codex` and `claude` executables on `$PATH`:
1. `install` deploys the 10-file plugin bundle (`mcp_config.json`,
   `skills/{codex,claude,grok-build}/SKILL.md`, etc.) and `uninstall --purge`
   removes `agent-sessions.json` and `agent-runtimes/` while leaving Antigravity
   host config untouched.
2. Sidecar UI HTTP `/_api/get_settings`, `/_api/save_settings` (enabling `codex`,
   `claude`, `grok_build`; rejecting `xai-...` keys; saving/clearing `grok_...`
   key with redacted hint & `0600` `auth/grok-build.json`), and
   `/_api/test_agent_provider`.
3. `agy-companion mcp` stdio JSON-RPC 2.0 loop: `initialize`, `tools/list`,
   disabled-provider refusal, live config reload via Sidecar `/_api/save_settings`
   without restarting `mcp`, `plan` vs `agent` args, stdin prompt delivery,
   `notifications/progress` streaming, per-workspace session resume,
   `cwd`-mismatch refusal unless `new_session=true`, `agents_status`, and `C1`
   zero-prompt/response persistence in `0600` `agent-sessions.json`.
"""

from __future__ import annotations

import json
import os
import queue
import stat
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any

from harness import (
    E2ETestCase,
    IsolatedEnv,
    find_free_port,
    run_cli,
)


EXPECTED_PLUGIN_FILES: frozenset[str] = frozenset(
    {
        "assets/logo.svg",
        "mcp_config.json",
        "plugin.json",
        "scripts/run-companion.sh",
        "sidecars/proxy/sidecar.json",
        "skills/claude/SKILL.md",
        "skills/codex/SKILL.md",
        "skills/companion/SKILL.md",
        "skills/grok-build/SKILL.md",
    }
)


def _write_fake_executable(fake_bin: Path, name: str, python_source: str) -> Path:
    """Create a cross-platform executable script named `name` inside `fake_bin`."""
    fake_bin.mkdir(parents=True, exist_ok=True)
    py_path = fake_bin / f".{name}_impl.py"
    py_path.write_text(python_source, encoding="utf-8")
    if os.name == "nt":
        cmd_path = fake_bin / f"{name}.cmd"
        cmd_path.write_text(
            f'@echo off\r\n"{sys.executable}" -B "{py_path}" %*\r\n',
            encoding="utf-8",
        )
        return cmd_path

    wrapper_path = fake_bin / name
    wrapper_path.write_text(
        f'#!/bin/sh\nexec "{sys.executable}" -B "{py_path}" "$@"\n',
        encoding="utf-8",
    )
    os.chmod(wrapper_path, 0o755)
    return wrapper_path


def _install_fake_agent_clis(
    env: IsolatedEnv,
    *,
    codex_log: Path | None = None,
    claude_log: Path | None = None,
) -> Path:
    """Install fake `codex` and `claude` binaries under `<env.root>/fake_bin`."""
    fake_bin = env.root / "fake_bin"
    codex_log_str = str(codex_log) if codex_log is not None else ""
    claude_log_str = str(claude_log) if claude_log is not None else ""

    codex_src = f"""import json, os, sys
args = sys.argv[1:]
if args == ["--version"]:
    print("codex-cli 0.99.0")
    sys.exit(0)
if len(args) >= 2 and args[:2] == ["login", "status"]:
    print("Logged in using ChatGPT")
    sys.exit(0)
prompt = sys.stdin.read()
log_path = {codex_log_str!r}
if log_path:
    entry = {{
        "args": args,
        "cwd": os.getcwd(),
        "prompt": prompt,
        "env_scrubbed": {{
            "GOOGLE_GEMINI_BASE_URL": os.environ.get("GOOGLE_GEMINI_BASE_URL"),
            "GEMINI_API_KEY": os.environ.get("GEMINI_API_KEY"),
            "AGY_COMPANION_CONFIG": os.environ.get("AGY_COMPANION_CONFIG"),
        }},
    }}
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry) + "\\n")
print(json.dumps({{"type": "thread.started", "thread_id": "thr-codex-e2e-1"}}), flush=True)
print(json.dumps({{"type": "item.completed", "item": {{"type": "agent_message", "text": "CODEX_REPLY:" + prompt}}}}), flush=True)
print(json.dumps({{"type": "turn.completed", "usage": {{"input_tokens": 21, "output_tokens": 9}}}}), flush=True)
"""

    claude_src = f"""import json, os, sys
args = sys.argv[1:]
if args == ["--version"]:
    print("2.1.330 (Claude Code)")
    sys.exit(0)
if len(args) >= 2 and args[:2] == ["auth", "status"]:
    print(json.dumps({{
        "loggedIn": True,
        "authMethod": "oauth",
        "apiProvider": "firstParty",
        "subscriptionType": "max",
    }}))
    sys.exit(0)
prompt = sys.stdin.read()
log_path = {claude_log_str!r}
if log_path:
    entry = {{
        "args": args,
        "cwd": os.getcwd(),
        "prompt": prompt,
        "env_scrubbed": {{
            "GOOGLE_GEMINI_BASE_URL": os.environ.get("GOOGLE_GEMINI_BASE_URL"),
            "GEMINI_API_KEY": os.environ.get("GEMINI_API_KEY"),
            "AGY_COMPANION_CONFIG": os.environ.get("AGY_COMPANION_CONFIG"),
        }},
    }}
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry) + "\\n")
sid = "11111111-2222-3333-4444-555555555555"
print(json.dumps({{"type": "system", "subtype": "init", "session_id": sid}}), flush=True)
print(json.dumps({{"type": "assistant", "session_id": sid, "message": {{"content": [{{"type": "text", "text": "CLAUDE_REPLY:" + prompt}}]}}}}), flush=True)
print(json.dumps({{"type": "result", "subtype": "success", "session_id": sid, "result": "CLAUDE_REPLY:" + prompt}}), flush=True)
"""

    _write_fake_executable(fake_bin, "codex", codex_src)
    _write_fake_executable(fake_bin, "claude", claude_src)
    return fake_bin


class McpStdioClient:
    """Managed JSON-RPC 2.0 stdio client for `agy-companion mcp`."""

    def __init__(
        self,
        binary: Path,
        *,
        config_path: Path,
        env: dict[str, str],
    ) -> None:
        self._cmd = [str(binary), "mcp", "--config", str(config_path)]
        self._env = dict(env)
        self._proc: subprocess.Popen[bytes] | None = None
        self._queue: queue.Queue[dict[str, Any] | Exception | None] = queue.Queue()
        self._stderr_chunks: list[bytes] = []
        self._stderr_lock = threading.Lock()
        self._stdout_thread: threading.Thread | None = None
        self._stderr_thread: threading.Thread | None = None
        self._next_id = 0

    def start(self) -> McpStdioClient:
        kwargs: dict[str, Any] = {
            "stdin": subprocess.PIPE,
            "stdout": subprocess.PIPE,
            "stderr": subprocess.PIPE,
            "env": self._env,
            "bufsize": 0,
        }
        if os.name != "nt":
            kwargs["start_new_session"] = True
        self._proc = subprocess.Popen(self._cmd, **kwargs)
        assert self._proc.stdout is not None
        assert self._proc.stderr is not None

        stdout_pipe = self._proc.stdout
        stderr_pipe = self._proc.stderr

        def _read_stdout() -> None:
            try:
                while True:
                    line = stdout_pipe.readline()
                    if not line:
                        self._queue.put(None)
                        break
                    decoded = line.decode("utf-8", errors="strict").strip()
                    if not decoded:
                        continue
                    self._queue.put(json.loads(decoded))
            except Exception as exc:  # pragma: no cover - surfaced on caller wait
                self._queue.put(exc)

        def _read_stderr() -> None:
            try:
                while True:
                    chunk = stderr_pipe.read(4096)
                    if not chunk:
                        break
                    with self._stderr_lock:
                        self._stderr_chunks.append(chunk)
            except (OSError, ValueError):
                pass

        self._stdout_thread = threading.Thread(target=_read_stdout, daemon=True)
        self._stderr_thread = threading.Thread(target=_read_stderr, daemon=True)
        self._stdout_thread.start()
        self._stderr_thread.start()
        return self

    @property
    def stderr_text(self) -> str:
        with self._stderr_lock:
            return b"".join(self._stderr_chunks).decode("utf-8", errors="replace")

    def notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        assert self._proc is not None and self._proc.stdin is not None
        msg: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            msg["params"] = params
        raw = (json.dumps(msg) + "\n").encode("utf-8")
        self._proc.stdin.write(raw)
        self._proc.stdin.flush()

    def request(
        self,
        method: str,
        params: dict[str, Any] | None = None,
        *,
        timeout: float = 10.0,
    ) -> tuple[dict[str, Any], list[dict[str, Any]]]:
        """Send one JSON-RPC request and return `(response_msg, notifications)`."""
        assert self._proc is not None and self._proc.stdin is not None
        self._next_id += 1
        req_id = self._next_id
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            payload["params"] = params
        self._proc.stdin.write((json.dumps(payload) + "\n").encode("utf-8"))
        self._proc.stdin.flush()

        notifications: list[dict[str, Any]] = []
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"Timed out waiting for MCP response to {method} (id={req_id}).\n"
                    f"stderr:\n{self.stderr_text}"
                )
            try:
                item = self._queue.get(timeout=remaining)
            except queue.Empty as exc:
                raise TimeoutError(
                    f"Timed out waiting for MCP response to {method} (id={req_id}).\n"
                    f"stderr:\n{self.stderr_text}"
                ) from exc
            if item is None:
                raise RuntimeError(
                    f"MCP server closed stdout before responding to {method}.\n"
                    f"stderr:\n{self.stderr_text}"
                )
            if isinstance(item, Exception):
                raise RuntimeError(
                    f"MCP stdout parse failure during {method}: {item}\nstderr:\n{self.stderr_text}"
                ) from item
            if "id" not in item:
                notifications.append(item)
                continue
            if item.get("id") == req_id:
                return item, notifications

    def close(self) -> None:
        proc = self._proc
        self._proc = None
        if proc is None:
            return
        if proc.stdin is not None:
            try:
                proc.stdin.close()
            except OSError:
                pass
        if proc.poll() is None:
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                if os.name != "nt":
                    try:
                        os.killpg(os.getpgid(proc.pid), 15)
                    except OSError:
                        pass
                try:
                    proc.terminate()
                    proc.wait(timeout=2.0)
                except (OSError, subprocess.TimeoutExpired):
                    try:
                        proc.kill()
                        proc.wait(timeout=2.0)
                    except (OSError, subprocess.TimeoutExpired):
                        pass
        for t in (self._stdout_thread, self._stderr_thread):
            if t is not None and t.is_alive():
                t.join(timeout=1.0)
        for pipe in (proc.stdout, proc.stderr):
            if pipe is not None:
                try:
                    pipe.close()
                except OSError:
                    pass

    def __enter__(self) -> McpStdioClient:
        return self.start()

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()


class TestAgentProviders(E2ETestCase):
    SUITE = "agent_providers"
    FEATURE = "AGENT_PROVIDERS"

    def test_agent_providers_install_10_files_and_uninstall_purge_cleanup(self) -> None:
        """install deploys the 10-file plugin bundle and uninstall --purge removes agent-sessions.json & agent-runtimes/."""
        binary = self.require_binary()
        env = self.make_env()
        self.register_pidfile_cleanup(env=env)
        cfg = env.write_config(env.make_config_dict(listen_port=find_free_port()))

        gemini_cfg = env.home_dir / ".gemini" / "config" / "config.json"
        gemini_cfg.parent.mkdir(parents=True, exist_ok=True)
        gemini_cfg.write_text('{"keep":"antigravity"}\n', encoding="utf-8")

        plugins_dir = env.root / "plugins"
        proc_env = env.build_env(extra={"SHELL": "/bin/zsh", "ZDOTDIR": str(env.home_dir)})

        inst = run_cli(
            [
                str(binary),
                "install",
                "--plugins-dir",
                str(plugins_dir),
                "--no-launcher-hook",
                "--no-start-proxy",
                "--json",
            ],
            env=proc_env,
            timeout=30.0,
        )
        self.assertEqual(inst.returncode, 0, f"{inst.stdout}\n{inst.stderr}")
        self.assertIs(inst.json_stdout().get("ok"), True)

        installed = plugins_dir / "agy-companion"
        deployed_rel = {
            p.relative_to(installed).as_posix()
            for p in installed.rglob("*")
            if p.is_file() and not p.is_symlink()
        }
        self.assertEqual(len(deployed_rel), 10, f"Expected 10 plugin files, got {sorted(deployed_rel)}")
        self.assertTrue(
            EXPECTED_PLUGIN_FILES.issubset(deployed_rel),
            f"Missing expected plugin files: {sorted(EXPECTED_PLUGIN_FILES - deployed_rel)}",
        )

        mcp_cfg = json.loads((installed / "mcp_config.json").read_text(encoding="utf-8"))
        agent_srv = mcp_cfg["mcpServers"]["agent"]
        self.assertEqual(agent_srv["tools"]["delegate"]["eager"], True)
        if os.name == "nt":
            self.assertEqual(agent_srv["args"], ["mcp"])
        else:
            self.assertEqual(agent_srv["command"], "bash")
            self.assertEqual(agent_srv["args"], ["scripts/run-companion.sh", "mcp"])

        for skill in ("codex", "claude", "grok-build"):
            skill_text = (installed / "skills" / skill / "SKILL.md").read_text(encoding="utf-8")
            self.assertIn(f"name: {skill}", skill_text)

        # Populate runtime sub-agent artifacts and verify --dry-run --purge leaves them intact.
        sessions_file = env.data_dir / "agent-sessions.json"
        sessions_lock = env.data_dir / ".agent-sessions.lock"
        runtimes_dir = env.data_dir / "agent-runtimes" / "grok-build"
        runtimes_dir.mkdir(parents=True, exist_ok=True)
        (runtimes_dir / "marker.txt").write_text("runtime-canary", encoding="utf-8")
        sessions_file.write_text('{"schema_version":1,"sessions":{}}\n', encoding="utf-8")
        sessions_lock.write_text("", encoding="utf-8")

        dry = run_cli(
            [
                str(binary),
                "uninstall",
                "--plugins-dir",
                str(plugins_dir),
                "--dry-run",
                "--purge",
                "--json",
            ],
            env=proc_env,
            timeout=30.0,
        )
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertTrue(sessions_file.is_file())
        self.assertTrue(runtimes_dir.is_dir())

        purge = run_cli(
            [
                str(binary),
                "uninstall",
                "--plugins-dir",
                str(plugins_dir),
                "--purge",
                "--json",
            ],
            env=proc_env,
            timeout=30.0,
        )
        self.assertEqual(purge.returncode, 0, purge.stderr)
        self.assertIs(purge.json_stdout().get("purge"), True)
        self.assertFalse(cfg.exists())
        self.assertFalse(installed.exists())
        self.assertFalse(sessions_file.exists())
        self.assertFalse(sessions_lock.exists())
        self.assertFalse((env.data_dir / "agent-runtimes").exists())
        self.assertEqual(gemini_cfg.read_text(encoding="utf-8"), '{"keep":"antigravity"}\n')

    def test_agent_providers_sidecar_http_settings_key_redaction_and_probe(self) -> None:
        """Sidecar UI validates grok_ vs xai- keys, stores 0600 auth/grok-build.json, redacts hints, and tests providers."""
        env = self.make_env()
        cfg = env.write_config(env.make_config_dict(listen_port=find_free_port()))
        fake_bin = _install_fake_agent_clis(env)
        path_env = f"{fake_bin}{os.pathsep}{os.environ.get('PATH', '')}"

        ui = self.start_sidecar_ui(env, config_path=cfg, extra_env={"PATH": path_env})

        r_init = ui.call_api("get_settings", {})
        self.assertEqual(r_init.status, 200, r_init.text)
        snap_init = r_init.json()
        self.assertNotIn("agent_providers", snap_init["config"])

        # Reject xai-... Model API keys for Grok Build without writing auth/grok-build.json.
        r_xai = ui.call_api(
            "save_settings",
            {"agent_providers": {"grok_build": {"api_key": {"set": "xai-not-a-grok-build-key-1234"}}}},
        )
        self.assertEqual(r_xai.status, 400, r_xai.text)
        self.assertIs(r_xai.json().get("ok"), False)
        grok_auth = env.auth_dir / "grok-build.json"
        self.assertFalse(grok_auth.exists())

        # Enable all three harnesses and save a grok_... key.
        synthetic_grok_key = "grok_e2e_test_secret_key_9876"
        r_save = ui.call_api(
            "save_settings",
            {
                "agent_providers": {
                    "codex": {"enabled": True, "default_mode": "plan"},
                    "claude": {"enabled": True, "default_mode": "agent"},
                    "grok_build": {
                        "enabled": True,
                        "default_mode": "plan",
                        "api_key": {"set": synthetic_grok_key},
                    },
                }
            },
        )
        self.assertEqual(r_save.status, 200, r_save.text)
        self.assertNotIn(synthetic_grok_key, r_save.text)
        saved_ap = r_save.json()["config"]["agent_providers"]
        self.assertIs(saved_ap["codex"]["enabled"], True)
        self.assertIs(saved_ap["claude"]["enabled"], True)
        self.assertEqual(saved_ap["claude"]["default_mode"], "agent")
        self.assertIs(saved_ap["grok_build"]["enabled"], True)
        self.assertIs(saved_ap["grok_build"]["api_key_configured"], True)
        self.assertEqual(saved_ap["grok_build"]["api_key_hint"], "grok...9876")

        # Secret stored in 0700 auth/ / 0600 auth/grok-build.json and never in config.json.
        self.assertTrue(grok_auth.is_file())
        self.assertNotIn(synthetic_grok_key, cfg.read_text(encoding="utf-8"))
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(env.auth_dir).st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(os.lstat(grok_auth).st_mode), 0o600)

        # Follow-up get_settings preserves redacted hint without leaking key.
        r_after = ui.call_api("get_settings", {})
        self.assertEqual(r_after.status, 200, r_after.text)
        self.assertNotIn(synthetic_grok_key, r_after.text)
        after_ap = r_after.json()["config"]["agent_providers"]
        self.assertEqual(after_ap["grok_build"]["api_key_hint"], "grok...9876")

        # Test agent providers via /_api/test_agent_provider.
        r_codex = ui.call_api("test_agent_provider", {"provider": "codex"})
        self.assertEqual(r_codex.status, 200, r_codex.text)
        codex_body = r_codex.json()
        self.assertIs(codex_body.get("ok"), True, codex_body)
        self.assertEqual(codex_body.get("provider"), "codex")
        self.assertIs(codex_body["status"]["cli_found"], True)
        self.assertEqual(codex_body["status"]["cli_version"], "0.99.0")
        self.assertIs(codex_body["status"]["authenticated"], True)

        r_claude = ui.call_api("test_agent_provider", {"provider": "claude"})
        self.assertEqual(r_claude.status, 200, r_claude.text)
        claude_body = r_claude.json()
        self.assertIs(claude_body.get("ok"), True, claude_body)
        self.assertEqual(claude_body.get("provider"), "claude")
        self.assertIs(claude_body["status"]["cli_found"], True)
        self.assertEqual(claude_body["status"]["cli_version"], "2.1.330")
        self.assertIs(claude_body["status"]["authenticated"], True)
        self.assertEqual(claude_body["status"]["plan_hint"], "max")

        r_grok = ui.call_api("test_agent_provider", {"provider": "grok-build"})
        self.assertEqual(r_grok.status, 200, r_grok.text)
        self.assertNotIn(synthetic_grok_key, r_grok.text)
        self.assertEqual(r_grok.json().get("provider"), "grok-build")
        self.assertIsInstance(r_grok.json().get("status"), dict)

        # Clear Grok Build key and verify file removal + redacted state reset.
        r_clear = ui.call_api(
            "save_settings",
            {"agent_providers": {"grok_build": {"api_key": "clear"}}},
        )
        self.assertEqual(r_clear.status, 200, r_clear.text)
        self.assertFalse(grok_auth.exists())
        cleared_gb = r_clear.json()["config"]["agent_providers"]["grok_build"]
        self.assertIs(cleared_gb["api_key_configured"], False)
        self.assertIsNone(cleared_gb.get("api_key_hint"))

    def test_agent_providers_mcp_live_reload_modes_resume_cwd_guard_and_c1(self) -> None:
        """agy-companion mcp handles initialize/tools, disabled refusal, live Sidecar reload, plan/agent, progress, resume, cwd guard & C1."""
        binary = self.require_binary()
        env = self.make_env()
        cfg = env.write_config(env.make_config_dict(listen_port=find_free_port()))

        codex_log = env.root / "codex_calls.jsonl"
        claude_log = env.root / "claude_calls.jsonl"
        fake_bin = _install_fake_agent_clis(env, codex_log=codex_log, claude_log=claude_log)
        ws1 = env.root / "ws1"
        ws2 = env.root / "ws2"
        ws1.mkdir()
        ws2.mkdir()
        ws1_real = str(ws1.resolve())
        ws2_real = str(ws2.resolve())

        path_env = f"{fake_bin}{os.pathsep}{os.environ.get('PATH', '')}"
        ui = self.start_sidecar_ui(env, config_path=cfg, extra_env={"PATH": path_env})

        mcp_env = env.build_env(
            extra={
                "PATH": path_env,
                "GOOGLE_GEMINI_BASE_URL": "http://127.0.0.1:1",
                "GEMINI_API_KEY": "hostile-leaked-key",
            }
        )
        mcp = self.stack.enter_context(
            McpStdioClient(binary, config_path=cfg, env=mcp_env)
        )

        # 1. initialize -> notifications/initialized -> tools/list
        init_resp, _ = mcp.request(
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "e2e-client", "version": "1.0"},
            },
        )
        self.assertEqual(init_resp["result"]["serverInfo"]["name"], "agy-companion-agent")
        mcp.notify("notifications/initialized")

        tools_resp, _ = mcp.request("tools/list", {})
        tools = {t["name"]: t for t in tools_resp["result"]["tools"]}
        self.assertEqual(set(tools.keys()), {"delegate", "agents_status"})
        self.assertEqual(tools["delegate"]["inputSchema"]["required"], ["agent", "prompt", "cwd"])

        # 2. agents_status returns non-secret readiness info while disabled.
        status_resp, _ = mcp.request(
            "tools/call",
            {"name": "agents_status", "arguments": {}},
        )
        self.assertFalse(status_resp["result"].get("isError", False))
        status_payload = json.loads(status_resp["result"]["content"][0]["text"])
        self.assertIs(status_payload["providers"]["codex"]["enabled"], False)
        self.assertIs(status_payload["providers"]["codex"]["runtime"]["cli_found"], True)
        self.assertIs(status_payload["providers"]["codex"]["runtime"]["authenticated"], True)
        self.assertIs(status_payload["providers"]["claude"]["enabled"], False)
        self.assertIs(status_payload["providers"]["claude"]["runtime"]["cli_found"], True)

        # 3. Disabled-provider refusal when enabled: false.
        disabled_resp, _ = mcp.request(
            "tools/call",
            {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": "should not run",
                    "cwd": str(ws1),
                },
            },
        )
        self.assertIs(disabled_resp["result"].get("isError"), True)
        self.assertIn("disabled", disabled_resp["result"]["content"][0]["text"].lower())
        self.assertFalse(codex_log.exists())

        # 4. Live config reload via Sidecar UI /_api/save_settings WITHOUT restarting `mcp`.
        r_enable = ui.call_api(
            "save_settings",
            {
                "agent_providers": {
                    "codex": {"enabled": True, "default_mode": "plan"},
                    "claude": {"enabled": True, "default_mode": "agent"},
                }
            },
        )
        self.assertEqual(r_enable.status, 200, r_enable.text)

        status_after, _ = mcp.request(
            "tools/call",
            {"name": "agents_status", "arguments": {}},
        )
        status_after_json = json.loads(status_after["result"]["content"][0]["text"])
        self.assertIs(status_after_json["providers"]["codex"]["enabled"], True)
        self.assertIs(status_after_json["providers"]["claude"]["enabled"], True)

        # 5. Codex plan mode + progressToken + stdin prompt + env scrub.
        codex_prompt_1 = "C1_SECRET_CODEX_PROMPT_ALPHA"
        codex_res_1, codex_notifs_1 = mcp.request(
            "tools/call",
            {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": codex_prompt_1,
                    "cwd": str(ws1),
                    "mode": "plan",
                },
                "_meta": {"progressToken": "tok-codex-1"},
            },
        )
        self.assertFalse(codex_res_1["result"].get("isError", False), codex_res_1)
        self.assertIn(f"CODEX_REPLY:{codex_prompt_1}", codex_res_1["result"]["content"][0]["text"])
        self.assertTrue(
            any(
                n.get("method") == "notifications/progress"
                and n.get("params", {}).get("progressToken") == "tok-codex-1"
                for n in codex_notifs_1
            ),
            f"Expected notifications/progress for tok-codex-1, got {codex_notifs_1}",
        )

        # 6. Second Codex call in same cwd resumes session in agent mode.
        codex_prompt_2 = "C1_SECRET_CODEX_PROMPT_BETA"
        codex_res_2, _ = mcp.request(
            "tools/call",
            {
                "name": "delegate",
                "arguments": {
                    "agent": "codex",
                    "prompt": codex_prompt_2,
                    "cwd": str(ws1),
                    "mode": "agent",
                },
            },
        )
        self.assertFalse(codex_res_2["result"].get("isError", False), codex_res_2)
        self.assertIn(f"CODEX_REPLY:{codex_prompt_2}", codex_res_2["result"]["content"][0]["text"])

        codex_calls = [json.loads(line) for line in codex_log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(len(codex_calls), 2)
        self.assertEqual(codex_calls[0]["prompt"], codex_prompt_1)
        self.assertEqual(codex_calls[0]["cwd"], ws1_real)
        self.assertEqual(codex_calls[0]["args"][:2], ["exec", "--json"])
        self.assertIn("read-only", codex_calls[0]["args"])
        self.assertEqual(codex_calls[0]["args"][-1], "-")
        self.assertNotIn(codex_prompt_1, " ".join(codex_calls[0]["args"]))
        self.assertEqual(
            codex_calls[0]["env_scrubbed"],
            {"GOOGLE_GEMINI_BASE_URL": None, "GEMINI_API_KEY": None, "AGY_COMPANION_CONFIG": None},
        )

        self.assertEqual(codex_calls[1]["prompt"], codex_prompt_2)
        self.assertEqual(codex_calls[1]["cwd"], ws1_real)
        self.assertEqual(codex_calls[1]["args"][:3], ["exec", "resume", "--json"])
        self.assertIn("thr-codex-e2e-1", codex_calls[1]["args"])
        self.assertTrue(any("workspace-write" in a for a in codex_calls[1]["args"]))
        self.assertEqual(codex_calls[1]["args"][-1], "-")

        # 7. Claude plan -> workspace resume in agent mode -> cwd mismatch refusal -> new_session=true.
        claude_prompt_1 = "C1_SECRET_CLAUDE_PROMPT_GAMMA"
        claude_res_1, claude_notifs_1 = mcp.request(
            "tools/call",
            {
                "name": "delegate",
                "arguments": {
                    "agent": "claude",
                    "prompt": claude_prompt_1,
                    "cwd": str(ws1),
                    "mode": "plan",
                },
                "_meta": {"progressToken": "tok-claude-1"},
            },
        )
        self.assertFalse(claude_res_1["result"].get("isError", False), claude_res_1)
        self.assertIn(f"CLAUDE_REPLY:{claude_prompt_1}", claude_res_1["result"]["content"][0]["text"])
        self.assertTrue(
            any(
                n.get("method") == "notifications/progress"
                and n.get("params", {}).get("progressToken") == "tok-claude-1"
                for n in claude_notifs_1
            ),
            f"Expected notifications/progress for tok-claude-1, got {claude_notifs_1}",
        )

        claude_prompt_2 = "C1_SECRET_CLAUDE_PROMPT_DELTA"
        claude_res_2, _ = mcp.request(
            "tools/call",
            {
                "name": "delegate",
                "arguments": {
                    "agent": "claude",
                    "prompt": claude_prompt_2,
                    "cwd": str(ws1),
                    "mode": "agent",
                },
            },
        )
        self.assertFalse(claude_res_2["result"].get("isError", False), claude_res_2)

        # Explicit session_id bound to ws1 refuses ws2 unless new_session=true.
        claude_res_pin, _ = mcp.request(
            "tools/call",
            {
                "name": "delegate",
                "arguments": {
                    "agent": "claude",
                    "prompt": "C1_SECRET_CLAUDE_PIN_1",
                    "cwd": str(ws1),
                    "mode": "plan",
                    "session_id": "pinned-e2e-session",
                },
            },
        )
        self.assertFalse(claude_res_pin["result"].get("isError", False), claude_res_pin)

        claude_res_mismatch, _ = mcp.request(
            "tools/call",
            {
                "name": "delegate",
                "arguments": {
                    "agent": "claude",
                    "prompt": "C1_SECRET_CLAUDE_MISMATCH",
                    "cwd": str(ws2),
                    "mode": "agent",
                    "session_id": "pinned-e2e-session",
                },
            },
        )
        self.assertIs(claude_res_mismatch["result"].get("isError"), True)
        self.assertIn("new_session=true", claude_res_mismatch["result"]["content"][0]["text"])

        claude_res_fresh, _ = mcp.request(
            "tools/call",
            {
                "name": "delegate",
                "arguments": {
                    "agent": "claude",
                    "prompt": "C1_SECRET_CLAUDE_FRESH_WS2",
                    "cwd": str(ws2),
                    "mode": "agent",
                    "session_id": "pinned-e2e-session",
                    "new_session": True,
                },
            },
        )
        self.assertFalse(claude_res_fresh["result"].get("isError", False), claude_res_fresh)

        claude_calls = [json.loads(line) for line in claude_log.read_text(encoding="utf-8").splitlines()]
        # 4 spawns total (mismatch did NOT spawn claude).
        self.assertEqual(len(claude_calls), 4)
        self.assertIn("--permission-mode", claude_calls[0]["args"])
        self.assertEqual(
            claude_calls[0]["args"][claude_calls[0]["args"].index("--permission-mode") + 1],
            "plan",
        )
        self.assertNotIn("--resume", claude_calls[0]["args"])

        self.assertEqual(
            claude_calls[1]["args"][claude_calls[1]["args"].index("--permission-mode") + 1],
            "auto",
        )
        self.assertIn("--resume", claude_calls[1]["args"])
        self.assertEqual(
            claude_calls[1]["args"][claude_calls[1]["args"].index("--resume") + 1],
            "11111111-2222-3333-4444-555555555555",
        )

        self.assertEqual(claude_calls[3]["cwd"], ws2_real)
        self.assertNotIn("--resume", claude_calls[3]["args"])
        self.assertEqual(
            claude_calls[3]["args"][claude_calls[3]["args"].index("--permission-mode") + 1],
            "auto",
        )

        # 8. C1 verification: 0600 agent-sessions.json exists and contains zero prompt/response text.
        sessions_path = env.data_dir / "agent-sessions.json"
        self.assertTrue(sessions_path.is_file(), f"Missing {sessions_path}")
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(sessions_path).st_mode), 0o600)
        sessions_raw = sessions_path.read_text(encoding="utf-8")
        for forbidden in (
            codex_prompt_1,
            codex_prompt_2,
            claude_prompt_1,
            claude_prompt_2,
            "C1_SECRET_CLAUDE_PIN_1",
            "C1_SECRET_CLAUDE_MISMATCH",
            "C1_SECRET_CLAUDE_FRESH_WS2",
            "CODEX_REPLY",
            "CLAUDE_REPLY",
        ):
            self.assertNotIn(forbidden, sessions_raw, f"C1 violation: {forbidden!r} leaked into agent-sessions.json")
        sessions_json = json.loads(sessions_raw)
        self.assertEqual(sessions_json.get("schema_version"), 1)
        self.assertIn("codex", sessions_json.get("sessions", {}))
        self.assertIn("claude", sessions_json.get("sessions", {}))
        self.assertIn("pinned-e2e-session", sessions_json["sessions"]["claude"])
