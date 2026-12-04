"""Slim pure-Python harness safety guardrails (`python3 -B e2e/run_e2e.py --self-test`).

Covers the essential harness contracts without requiring a compiled binary:
  1. `IsolatedEnv`: hostile env scrubbing (zero in-process `os.environ` mutation),
     ephemeral loopback port outside `RESERVED_PORT_RANGE`, `0600` config write, teardown.
  2. `PidfileReaper`: LIFO `ExitStack` teardown and 5-layer unsafe-target refusal.
"""

from __future__ import annotations

import contextlib
import http.server
import json
import os
import stat
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any

from harness import (
    E2E_DIR,
    E2ETestCase,
    IsolatedEnv,
    RESERVED_PORT_RANGE,
    SidecarUiClient,
    _is_addr_in_use_text,
    reap_env_daemons,
    reap_pidfile_daemon,
    register_pidfile_cleanup,
    run_cli,
)


class TestHarnessGuardrails(E2ETestCase):
    SUITE = "self"
    FEATURE = "SELF"

    def test_self_01_isolated_env_scrubbing_ephemeral_port_and_cleanup(self) -> None:
        """IsolatedEnv scrubs hostile env vars without mutating os.environ, avoids reserved ports, and cleans up."""
        iso = self.make_env()
        cfg = iso.make_config_dict()
        port = cfg["proxy"]["port"]
        self.assertIsInstance(port, int)
        self.assertGreater(port, 0)
        self.assertNotIn(port, RESERVED_PORT_RANGE)
        self.assertNotIn("api_key", cfg["providers"]["gemini"])
        self.assertFalse(iso.auth_dir.exists())
        auth_file = iso.write_gemini_auth("test-self-auth-key-01")
        self.assertEqual(auth_file, iso.gemini_auth_path)
        self.assertTrue(auth_file.is_file())
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(iso.auth_dir).st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(os.lstat(auth_file).st_mode), 0o600)

        hostile_vars = {
            "GEMINI_API_KEY": "hostile-test-key",
            "GOOGLE_API_KEY": "hostile-google-key",
            "GOOGLE_GEMINI_BASE_URL": "http://127.0.0.1:1",
            "CLOUD_CODE_URL": "http://127.0.0.1:1",
            "AGY_COMPANION_CONFIG": "/nonexistent/hostile.json",
            "AGY_COMPANION_UI_HTML": "/nonexistent/hostile.html",
            "HTTP_PROXY": "http://127.0.0.1:1",
            "HTTPS_PROXY": "http://127.0.0.1:1",
            "ALL_PROXY": "http://127.0.0.1:1",
            "NO_PROXY": "example.com",
            "http_proxy": "http://127.0.0.1:1",
            "https_proxy": "http://127.0.0.1:1",
            "all_proxy": "http://127.0.0.1:1",
            "no_proxy": "example.com",
            "RUST_LOG": "trace",
        }
        child_env = iso.build_env(extra=hostile_vars)
        child_script = (
            "import json, os, stat, sys\n"
            f"sys.path.insert(0, {str(E2E_DIR)!r})\n"
            "from harness import IsolatedEnv, RESERVED_PORT_RANGE\n"
            f"hostile_keys = {sorted(hostile_vars.keys())!r}\n"
            "with IsolatedEnv() as inner:\n"
            "    root = inner.root\n"
            "    built = inner.build_env()\n"
            "    cfg = inner.make_config_dict()\n"
            "    assert cfg['proxy']['port'] not in RESERVED_PORT_RANGE\n"
            "    for k in hostile_keys:\n"
            "        if k == 'AGY_COMPANION_CONFIG':\n"
            "            assert built[k] == str(inner.config_path)\n"
            "        else:\n"
            "            assert k not in built, f'leaked {k}'\n"
            "    for k in ('HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'TMPDIR', 'TEMP', 'TMP', 'APPDATA', 'LOCALAPPDATA', 'USERPROFILE'):\n"
            "        assert built[k].startswith(str(root)), f'{k} outside root: {built[k]}'\n"
            "    assert built.get('PYTHONDONTWRITEBYTECODE') == '1'\n"
            "    assert os.environ.get('GEMINI_API_KEY') == 'hostile-test-key'\n"
            "    written = inner.write_config(cfg, mode=0o600)\n"
            "    if os.name != 'nt':\n"
            "        assert stat.S_IMODE(os.lstat(written).st_mode) == 0o600\n"
            "assert not root.exists(), f'root not cleaned: {root}'\n"
            "print(json.dumps({'ok': True}))\n"
        )
        res = run_cli([sys.executable, "-B", "-c", child_script], env=child_env, timeout=10.0)
        self.assertEqual(res.returncode, 0, f"stdout={res.stdout}\nstderr={res.stderr}")
        self.assertIs(res.json_stdout().get("ok"), True)

    def test_self_02_pidfile_reaper_lifo_cleanup_and_unsafe_refusal(self) -> None:
        """PidfileReaper terminates matching detached sleeper in LIFO order and refuses unsafe targets."""
        if os.name == "nt":
            self.skipTest("POSIX pidfile reaper test")

        token1 = f"agy-self-reap-lifo-{os.getpid()}-{time.monotonic_ns()}"
        sleeper1 = subprocess.Popen(
            [sys.executable, "-B", "-c", "import time; time.sleep(30)", token1],
            start_new_session=True,
        )
        try:
            with contextlib.ExitStack() as stack:
                iso = stack.enter_context(IsolatedEnv())
                register_pidfile_cleanup(
                    stack,
                    iso.data_dir / "proxy.pid",
                    expected_cmdline_substr=token1,
                    timeout=2.0,
                )
                (iso.data_dir / "proxy.pid").write_text(
                    json.dumps({"pid": sleeper1.pid}), encoding="utf-8"
                )
            self.assertIsNotNone(sleeper1.wait(timeout=2.0))
        finally:
            if sleeper1.poll() is None:
                sleeper1.kill()
                sleeper1.wait(timeout=2.0)

        token2 = f"agy-self-reap-guard-{os.getpid()}-{time.monotonic_ns()}"
        sleeper2 = subprocess.Popen(
            [sys.executable, "-B", "-c", "import time; time.sleep(30)", token2],
            start_new_session=True,
        )
        try:
            iso = self.make_env()
            pid_file = iso.data_dir / "proxy.pid"
            pid_file.write_text(json.dumps({"pid": sleeper2.pid}), encoding="utf-8")

            self.assertFalse(reap_pidfile_daemon(pid_file, expected_cmdline_substr="wrong-token"))
            self.assertFalse(reap_pidfile_daemon(pid_file))

            sym = iso.data_dir / "proxy_sym.pid"
            os.symlink(pid_file, sym)
            self.assertFalse(reap_pidfile_daemon(sym, expected_cmdline_substr=token2))

            bad_file = iso.data_dir / "bad.pid"
            for bad_raw in (
                json.dumps({"pid": 0}),
                json.dumps({"pid": 1}),
                json.dumps({"pid": os.getpid()}),
                json.dumps({"pid": os.getppid()}),
                json.dumps({"pid": True}),
                json.dumps({"pid": 2**31}),
                "{not-json",
            ):
                bad_file.write_text(bad_raw, encoding="utf-8")
                self.assertFalse(reap_pidfile_daemon(bad_file, expected_cmdline_substr=token2))

            self.assertIsNone(sleeper2.poll(), "Sleeper must survive all unsafe refusal checks")
            self.assertTrue(reap_pidfile_daemon(pid_file, expected_cmdline_substr=token2, timeout=2.0))
            self.assertIsNotNone(sleeper2.wait(timeout=2.0))
            self.assertFalse(reap_pidfile_daemon(pid_file, expected_cmdline_substr=token2))
        finally:
            if sleeper2.poll() is None:
                sleeper2.kill()
                sleeper2.wait(timeout=2.0)

    def test_self_03_isolated_env_reaps_detached_daemon_without_pidfile_on_close(self) -> None:
        """IsolatedEnv.close() reaps detached env-scoped daemons writing files without ENOTEMPTY."""
        if os.name == "nt":
            self.skipTest("POSIX env-daemon reaper test")

        unrelated_token = f"agy-self-unrelated-{os.getpid()}-{time.monotonic_ns()}"
        unrelated = subprocess.Popen(
            [sys.executable, "-B", "-c", "import time; time.sleep(30)", "agy-companion", "serve", unrelated_token],
            start_new_session=True,
        )
        writer: subprocess.Popen[bytes] | None = None
        try:
            iso = IsolatedEnv()
            root = iso.root
            log_path = iso.data_dir / "proxy.log"
            log_path.write_text("started\n", encoding="utf-8")
            writer_code = (
                "import pathlib, sys, time\n"
                "d = pathlib.Path(sys.argv[1])\n"
                "i = 0\n"
                "while True:\n"
                "    try:\n"
                "        (d / f'churn-{i % 4}.tmp').write_text('x', encoding='utf-8')\n"
                "    except OSError:\n"
                "        pass\n"
                "    i += 1\n"
                "    time.sleep(0.005)\n"
            )
            # Simulate a detached `agy-companion serve --config <root>/skew/config.json`
            # process actively creating files in `iso.data_dir` without a `proxy.pid`.
            writer = subprocess.Popen(
                [
                    sys.executable,
                    "-B",
                    "-c",
                    writer_code,
                    str(iso.data_dir),
                    "agy-companion",
                    "serve",
                    "--config",
                    str(root / "skew" / "config.json"),
                ],
                start_new_session=True,
            )
            time.sleep(0.05)
            self.assertIsNone(writer.poll())

            iso.close()
            self.assertIsNotNone(writer.wait(timeout=2.0))
            self.assertFalse(root.exists(), f"IsolatedEnv root should be cleanly removed: {root}")
            self.assertIsNone(unrelated.poll(), "Unrelated process must not be signaled")
            self.assertEqual(reap_env_daemons(root, expected_cmdline_substr=unrelated_token), 0)
        finally:
            for proc in (writer, unrelated):
                if proc is not None and proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=2.0)

    def test_self_04_addr_in_use_text_and_sidecar_ui_bind_retry(self) -> None:
        """_is_addr_in_use_text matches Windows/POSIX errors; SidecarUiClient retries bind collisions up to 3x and resets stderr."""
        for text in (
            "Address already in use (os error 98)",
            "Address already in use (os error 48)",
            "EADDRINUSE",
            "WSAEADDRINUSE",
            "AddrInUse",
            "Only one usage of each socket address (protocol/network address/port) is normally permitted. (os error 10048)",
        ):
            self.assertTrue(_is_addr_in_use_text(text), f"Expected match for {text!r}")
        for text in ("connection refused", "HTTP 500", ""):
            self.assertFalse(_is_addr_in_use_text(text), f"Unexpected match for {text!r}")

        iso = self.make_env()
        attempt_file = iso.root / "attempts.txt"
        attempt_file.write_text("0", encoding="utf-8")

        # Alien server holding attempt-1 port with valid Sidecar headers to prove
        # SidecarUiClient does NOT falsely adopt a parallel worker's Sidecar UI when
        # its own child reports a bind failure on stderr.
        class _AlienHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt: str, *args: Any) -> None:
                return

            def do_GET(self) -> None:  # noqa: N802
                wait_end = time.monotonic() + 0.5
                while time.monotonic() < wait_end:
                    try:
                        if int(attempt_file.read_text(encoding="utf-8")) >= 1:
                            break
                    except (OSError, ValueError):
                        pass
                    time.sleep(0.01)
                time.sleep(0.05)
                body = b"<html><body>ALIEN-SIDECAR</body></html>"
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("X-Content-Type-Options", "nosniff")
                self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        alien_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _AlienHandler)
        alien_port = int(alien_srv.server_address[1])
        alien_thread = threading.Thread(target=alien_srv.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
        alien_thread.start()
        self.stack.callback(alien_srv.server_close)
        self.stack.callback(alien_srv.shutdown)

        fake_sidecar = (
            "import http.server, os, pathlib, sys, time\n"
            "counter = pathlib.Path(sys.argv[1])\n"
            "n = int(counter.read_text(encoding='utf-8')) + 1\n"
            "port = int(os.environ['ANTIGRAVITY_SIDECAR_WEB_PORT'])\n"
            "if n < 3:\n"
            "    sys.stderr.write('WARN failed to start sidecar Web UI server; continuing proxy startup error=Only one usage of each socket address (os error 10048)\\n')\n"
            "    sys.stderr.flush()\n"
            "    counter.write_text(str(n), encoding='utf-8')\n"
            "    time.sleep(30)\n"
            "    sys.exit(0)\n"
            "sys.stderr.write('attempt-3-clean-stderr\\n')\n"
            "sys.stderr.flush()\n"
            "counter.write_text(str(n), encoding='utf-8')\n"
            "class H(http.server.BaseHTTPRequestHandler):\n"
            "    def log_message(self, fmt, *args): return\n"
            "    def do_GET(self):\n"
            "        body = b'<html><body>V1-OVERRIDE</body></html>'\n"
            "        self.send_response(200)\n"
            "        self.send_header('Content-Type', 'text/html; charset=utf-8')\n"
            "        self.send_header('X-Content-Type-Options', 'nosniff')\n"
            "        self.send_header('Content-Security-Policy', \"default-src 'none'; script-src 'unsafe-inline'\")\n"
            "        self.send_header('Content-Length', str(len(body)))\n"
            "        self.end_headers()\n"
            "        self.wfile.write(body)\n"
            "http.server.ThreadingHTTPServer(('127.0.0.1', port), H).serve_forever(poll_interval=0.01)\n"
        )
        proc_env = iso.build_env(
            extra={
                "ANTIGRAVITY_SIDECAR_WEB_PORT": str(alien_port),
                "ANTIGRAVITY_SIDECAR_UI_TOKEN": "self-test-token",
            }
        )
        client = self.stack.enter_context(
            SidecarUiClient(
                [sys.executable, "-B", "-c", fake_sidecar, str(attempt_file)],
                env=proc_env,
                sidecar_port=alien_port,
                token="self-test-token",
                ready_timeout=3.0,
            )
        )
        self.assertEqual(int(attempt_file.read_text(encoding="utf-8")), 3)
        self.assertNotEqual(client.sidecar_port, alien_port)
        self.assertEqual(client.env["ANTIGRAVITY_SIDECAR_WEB_PORT"], str(client.sidecar_port))
        self.assertIn("attempt-3-clean-stderr", client.stderr_text)
        self.assertNotIn("10048", client.stderr_text)
        self.assertNotIn("failed to start sidecar Web UI server", client.stderr_text)
        html = client.get_html()
        self.assertEqual(html.status, 200)
        self.assertIn("V1-OVERRIDE", html.text)

        # Exhausting retries (allow_port_retry=False) fails fast with stderr included.
        attempt_file.write_text("0", encoding="utf-8")
        no_retry_env = iso.build_env(
            extra={
                "ANTIGRAVITY_SIDECAR_WEB_PORT": str(alien_port),
                "ANTIGRAVITY_SIDECAR_UI_TOKEN": "self-test-token",
            }
        )
        failing_client = SidecarUiClient(
            [sys.executable, "-B", "-c", fake_sidecar, str(attempt_file)],
            env=no_retry_env,
            sidecar_port=alien_port,
            token="self-test-token",
            ready_timeout=2.0,
            allow_port_retry=False,
        )
        with self.assertRaises(TimeoutError) as ctx:
            failing_client.start()
        self.assertIn("10048", str(ctx.exception))
        self.assertIsNone(failing_client._proc)

    def test_self_05_sidecar_ui_header_validation_and_timeout_stderr(self) -> None:
        """SidecarUiClient validates 200 + nosniff + CSP default-src 'none' (without checking body text) and includes stderr in TimeoutError."""
        mode = {"status": 500, "headers": {"X-Content-Type-Options": "nosniff", "Content-Security-Policy": "default-src 'none'"}, "body": b"err"}

        class _ProbeHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt: str, *args: Any) -> None:
                return

            def do_GET(self) -> None:  # noqa: N802
                body = mode["body"]
                self.send_response(int(mode["status"]))
                for k, v in mode["headers"].items():
                    self.send_header(k, v)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _ProbeHandler)
        port = int(srv.server_address[1])
        t = threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
        t.start()
        self.stack.callback(srv.server_close)
        self.stack.callback(srv.shutdown)

        iso = self.make_env()
        sleeper_cmd = [
            sys.executable,
            "-B",
            "-c",
            "import sys, time; sys.stderr.write('self-test-stderr-marker\\n'); sys.stderr.flush(); time.sleep(30)",
        ]

        cases = [
            (
                "http_500_rejected",
                500,
                {"X-Content-Type-Options": "nosniff", "Content-Security-Policy": "default-src 'none'"},
                b"error",
            ),
            (
                "missing_nosniff_rejected",
                200,
                {"Content-Security-Policy": "default-src 'none'"},
                b"<html><body>foreign</body></html>",
            ),
            (
                "missing_csp_rejected",
                200,
                {"X-Content-Type-Options": "nosniff", "Content-Security-Policy": "default-src 'self'"},
                b"<html><body>foreign</body></html>",
            ),
        ]
        for label, status, headers, body in cases:
            with self.subTest(label=label):
                mode["status"] = status
                mode["headers"] = headers
                mode["body"] = body
                env = iso.build_env(extra={"ANTIGRAVITY_SIDECAR_WEB_PORT": str(port)})
                client = SidecarUiClient(
                    sleeper_cmd,
                    env=env,
                    sidecar_port=port,
                    token="self-test-token",
                    ready_timeout=0.25,
                    allow_port_retry=False,
                )
                with self.assertRaises(TimeoutError) as ctx:
                    client.start()
                self.assertIn("self-test-stderr-marker", str(ctx.exception))
                self.assertIsNone(client._proc)

        # Custom HTML override (no "Antigravity Companion" in body) succeeds with valid headers.
        mode["status"] = 200
        mode["headers"] = {
            "X-Content-Type-Options": "nosniff",
            "Content-Security-Policy": "default-src 'none'; script-src 'unsafe-inline'",
        }
        mode["body"] = b"<html><body>V1-OVERRIDE</body></html>"
        ok_env = iso.build_env(extra={"ANTIGRAVITY_SIDECAR_WEB_PORT": str(port)})
        ok_client = self.stack.enter_context(
            SidecarUiClient(
                sleeper_cmd,
                env=ok_env,
                sidecar_port=port,
                token="self-test-token",
                ready_timeout=2.0,
                allow_port_retry=False,
            )
        )
        self.assertEqual(ok_client.get_html().text, "<html><body>V1-OVERRIDE</body></html>")
