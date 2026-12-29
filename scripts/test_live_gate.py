#!/usr/bin/env python3
"""Hermetic unit tests for e2e/live_gate.py and e2e/live/*."""

from __future__ import annotations

import json
import sys
import unittest
import urllib.error
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from e2e.live.probes import (  # noqa: E402
    _build_tool_roundtrip_turn1_body,
    classify_http_outcome,
    select_provider_targets,
    tool_calling_mode_for_target,
)
from e2e.live.report import build_scorecard, render_summary_markdown  # noqa: E402
from e2e.live.rings import run_ring1_agy_cli, run_ring3a_desktop_smoke  # noqa: E402
from e2e.live.sandbox import (  # noqa: E402
    SANDBOX_REFRESH_SENTINEL,
    CodexOAuthTrapServer,
    prepare_codex_auth_for_sandbox,
)


class LiveGateUnitTests(unittest.TestCase):
    def test_codex_auth_ttl_and_refresh_scrub(self) -> None:
        now_ms = 1_800_000_000_000
        fresh_raw = json.dumps(
            {
                "access_token": "tok_ok",
                "refresh_token": "rt_real_secret",
                "expires_at_ms": now_ms + 20 * 60 * 1000,
            }
        )
        res = prepare_codex_auth_for_sandbox(fresh_raw, now_ms=now_ms)
        self.assertTrue(res.ok)
        self.assertIsNotNone(res.scrubbed_json)
        parsed = json.loads(res.scrubbed_json or "{}")
        self.assertEqual(parsed["refresh_token"], SANDBOX_REFRESH_SENTINEL)
        self.assertNotIn("rt_real_secret", res.scrubbed_json or "")

        expiring_raw = json.dumps(
            {
                "access_token": "tok_low",
                "refresh_token": "rt_real_secret",
                "expires_at_ms": now_ms + 5 * 60 * 1000,
            }
        )
        bad = prepare_codex_auth_for_sandbox(expiring_raw, now_ms=now_ms)
        self.assertFalse(bad.ok)
        self.assertIn("15m", bad.reason or "")

        malformed = prepare_codex_auth_for_sandbox("{not-json", now_ms=now_ms)
        self.assertFalse(malformed.ok)

    def test_codex_oauth_trap_server_rejects_and_counts_hits(self) -> None:
        trap = CodexOAuthTrapServer()
        try:
            self.assertEqual(trap.hits, 0)
            req = urllib.request.Request(
                f"{trap.issuer_url}/oauth/token",
                data=b"grant_type=refresh_token",
                method="POST",
            )
            with self.assertRaises(urllib.error.HTTPError) as ctx:
                urllib.request.urlopen(req, timeout=2.0)
            self.assertEqual(ctx.exception.code, 403)
            self.assertEqual(trap.hits, 1)
        finally:
            trap.close_trap()

    def test_classify_http_outcome(self) -> None:
        self.assertEqual(classify_http_outcome(200), ("PASS", False, None))
        self.assertEqual(classify_http_outcome(402), ("BILLING_402", False, "billing_402"))
        self.assertEqual(classify_http_outcome(429, retry_after_s=10.0), ("RETRY", True, "rate_limited_429"))
        self.assertEqual(classify_http_outcome(429, retry_after_s=60.0), ("QUOTA_BLOCKED", False, "quota_429"))
        self.assertEqual(classify_http_outcome(429, retry_after_s=None), ("QUOTA_BLOCKED", False, "quota_429"))
        self.assertEqual(classify_http_outcome(503), ("RETRY", True, "upstream_5xx"))
        self.assertEqual(classify_http_outcome(400), ("FAIL", False, "http_400"))

    def test_select_provider_targets_covers_all_7_adapters(self) -> None:
        catalogs = {
            "openrouter_models": [
                {"id": "deepseek/deepseek-v4.1-flash-1214", "prompt_per_m": 0.1, "coding_ready": True, "supports_tools": True},
                {"id": "google/gemma-4-31b-it:free", "is_free": True, "coding_ready": True, "supports_tools": True},
            ],
            "opencode_go_models": [
                {"id": "deepseek-v4.1-flash", "training": False},
                {"id": "glm-5.4", "training": False},
                {"id": "gpt-6-luna", "training": False},
                {"id": "claude-sonnet-4-6", "training": False, "cache_write_per_m": 3.75},
            ],
        }
        all_provs = {"gemini", "openai-codex", "ollama", "openrouter", "opencode-go"}
        std = select_provider_targets("standard", catalogs, all_provs)
        adapters = {t.adapter for t in std}
        self.assertIn("GeminiProvider", adapters)
        self.assertIn("ResponsesAdapter<CodexDialect>", adapters)
        self.assertIn("OllamaProvider", adapters)
        self.assertIn("ChatCompletionAdapter<OpenRouterDialect>", adapters)
        self.assertIn("ChatCompletionAdapter<OpenCodeGoDialect>", adapters)
        self.assertIn("ResponsesAdapter<OpenCodeGoResponsesDialect>", adapters)
        self.assertIn("AnthropicMessagesAdapter", adapters)

        lean = select_provider_targets("lean", catalogs, all_provs)
        self.assertLess(len(lean), len(std))

        filtered = select_provider_targets("standard", catalogs, all_provs, provider_filter={"opencode-go"})
        self.assertTrue(all(t.provider == "opencode-go" for t in filtered))

        full = select_provider_targets("full", catalogs, all_provs)
        full_ids = {t.case_id for t in full}
        for expected_id in ("CDX-2", "OLL-4", "OLL-5", "OR-2"):
            self.assertIn(expected_id, full_ids)

    def test_opencode_go_responses_target_skips_retired_subq_1_4_free(self) -> None:
        seed_like = {
            "opencode_go_models": [
                {"id": "deepseek-v4.1-flash", "training": False},
                {"id": "subq-savant-1.4-free", "training": False},
                {"id": "gpt-6-luna", "training": False},
                {"id": "grok-4.7", "training": False},
            ],
        }
        seed_targets = select_provider_targets("standard", seed_like, {"opencode-go"})
        ocgo4_seed = next(t for t in seed_targets if t.case_id == "OCGO-4")
        self.assertEqual(ocgo4_seed.slug, "ocgo--gpt-6-luna")

        live_like = {
            "opencode_go_models": [
                {"id": "deepseek-v4.1-flash", "training": False},
                {"id": "subq-savant-1.4", "training": False},
                {"id": "subq-savant-1.5", "training": False},
                {"id": "gpt-6-luna", "training": False},
            ],
        }
        live_targets = select_provider_targets("standard", live_like, {"opencode-go"})
        ocgo4_live = next(t for t in live_targets if t.case_id == "OCGO-4")
        self.assertEqual(ocgo4_live.slug, "ocgo--subq-savant-1.5")

    def test_ring3a_desktop_smoke_missing_env_skips(self) -> None:
        res = run_ring3a_desktop_smoke(Path("/nonexistent"), ls_address="", csrf_token="")
        self.assertEqual(len(res), 1)
        self.assertEqual(res[0]["status"], "SKIPPED_UNCONFIGURED")

    def test_ring3a_desktop_smoke_mock_ls_roundtrip_and_cleanup(self) -> None:
        import http.server
        import socketserver
        import threading

        state = {"created": 0, "deleted": 0, "reqs": 1}

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                if self.path == "/api/stats":
                    body = json.dumps({"usage": {"requests": state["reqs"]}}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                self.send_response(404)
                self.end_headers()

            def do_POST(self) -> None:  # noqa: N802
                length = int(self.headers.get("Content-Length", "0") or "0")
                if length:
                    self.rfile.read(length)
                if self.path.endswith("/GetAvailableModels"):
                    payload = {"response": {"models": {"companion/gemma4:31b-off": {"modelUrl": "gemini-api://ollama--gemma4~c31b~eoff"}}}}
                elif self.path.endswith("/CreateConversation"):
                    state["created"] += 1
                    state["reqs"] += 1
                    payload = {"conversation": {"id": "conv-mock-1"}}
                elif self.path.endswith("/GetConversation"):
                    payload = {"id": "conv-mock-1", "state": {"runState": "RUN_STATE_IDLE"}}
                elif self.path.endswith("/DeleteConversation"):
                    state["deleted"] += 1
                    payload = {}
                else:
                    self.send_response(404)
                    self.end_headers()
                    return
                body = json.dumps(payload).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format: str, *args: object) -> None:  # noqa: A002
                return

        class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
            daemon_threads = True

        srv = Server(("127.0.0.1", 0), Handler)
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        try:
            port = srv.server_address[1]
            res = run_ring3a_desktop_smoke(
                Path("/nonexistent"),
                ls_address=f"127.0.0.1:{port}",
                csrf_token="csrf-test",
                proxy_port_override=port,
            )
            self.assertEqual(len(res), 1)
            self.assertEqual(res[0]["status"], "PASS")
            self.assertEqual(state["created"], 1)
            self.assertEqual(state["deleted"], 1)
        finally:
            srv.shutdown()
            srv.server_close()
            t.join(timeout=2.0)

    def test_scorecard_c1_allowlist_and_verdict(self) -> None:
        raw_cases = [
            {
                "case_id": "GEM-1",
                "provider": "gemini",
                "adapter": "GeminiProvider",
                "model": "gemini--gemini-3.8-flash",
                "effort": None,
                "status": "PASS",
                "http_status": 200,
                "retried": False,
                "latency_ms": 250,
                "usage_recorded": {"input_tokens": 40, "output_tokens": 5},
                "checks": {"sse_ok": True},
                "prompt": "SECRET_PROMPT_MUST_NOT_APPEAR",
                "raw_response": "AIzaSySecretMustNotAppear",
            }
        ]
        sc = build_scorecard(
            binary_version="agy-companion 0.4.4-dev.7",
            git_sha="abc1234",
            tier="standard",
            duration_s=12.3,
            cases=raw_cases,
        )
        dumped = json.dumps(sc)
        self.assertNotIn("SECRET_PROMPT_MUST_NOT_APPEAR", dumped)
        self.assertNotIn("AIzaSySecretMustNotAppear", dumped)
        self.assertEqual(sc["summary"]["verdict"], "PASS")
        md = render_summary_markdown(sc)
        self.assertIn("GEM-1", md)
        self.assertIn("PASS", md)

    def test_or2_uses_auto_tool_choice_while_non_reasoning_retains_any(self) -> None:
        catalogs = {
            "openrouter_models": [
                {"id": "deepseek/deepseek-v4.1-flash-1214", "prompt_per_m": 0.1, "coding_ready": True, "supports_tools": True},
                {"id": "google/gemma-4-31b-it:free", "is_free": True, "coding_ready": True, "supports_tools": True},
            ],
            "opencode_go_models": [
                {"id": "deepseek-v4.1-flash", "training": False},
                {"id": "gpt-6-luna", "training": False},
                {"id": "claude-sonnet-4-6", "training": False, "cache_write_per_m": 3.75},
            ],
        }
        all_provs = {"gemini", "openai-codex", "ollama", "openrouter", "opencode-go"}
        targets = {
            t.case_id: t
            for t in select_provider_targets("full", catalogs, all_provs)
        }
        or2 = targets["OR-2"]
        self.assertEqual(tool_calling_mode_for_target(or2), "AUTO")
        or2_body = _build_tool_roundtrip_turn1_body(or2, [])
        self.assertEqual(
            or2_body["toolConfig"]["functionCallingConfig"]["mode"],
            "AUTO",
        )

        for non_anthropic_case in ("GEM-1", "CDX-1", "OLL-3", "OR-1", "OCGO-1", "OCGO-4", "OCGO-5"):
            tgt = targets[non_anthropic_case]
            self.assertEqual(tool_calling_mode_for_target(tgt), "ANY", non_anthropic_case)
            body = _build_tool_roundtrip_turn1_body(tgt, [])
            self.assertEqual(
                body["toolConfig"]["functionCallingConfig"]["mode"],
                "ANY",
                non_anthropic_case,
            )

    def test_ring1_agy_cli_skips_unauthenticated_and_catches_timeout(self) -> None:
        import os
        import stat
        import tempfile
        from types import SimpleNamespace

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bin_dir = tmp_path / "bin"
            bin_dir.mkdir()
            marker = tmp_path / "prompt_invoked.flag"
            helper_py = bin_dir / "_fake_agy.py"

            def _write_fake_agy(body: str) -> None:
                helper_py.write_text(body, encoding="utf-8")
                if os.name == "nt":
                    agy_script = bin_dir / "agy.cmd"
                    agy_script.write_text(
                        f'@echo off\r\n"{sys.executable}" "{helper_py}" %*\r\n',
                        encoding="utf-8",
                    )
                else:
                    agy_script = bin_dir / "agy"
                    agy_script.write_text(
                        f'#!/bin/sh\nexec "{sys.executable}" "{helper_py}" "$@"\n',
                        encoding="utf-8",
                    )
                    agy_script.chmod(agy_script.stat().st_mode | stat.S_IXUSR)

            sandbox_env = os.environ.copy()
            sandbox_env["HOME"] = str(tmp_path / "empty_home")
            sandbox_env["USERPROFILE"] = str(tmp_path / "empty_home")
            sandbox_env["PATH"] = f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}"
            sandbox = SimpleNamespace(
                proxy_base_url="http://127.0.0.1:24141",
                env=sandbox_env,
            )

            # 1. Unauthenticated sandbox HOME: `agy login --status` exits 1; `-p` must never run.
            _write_fake_agy(
                "import sys\n"
                f"from pathlib import Path\n"
                "if sys.argv[1:3] == ['login', '--status']:\n"
                "    raise SystemExit(1)\n"
                f"Path({str(marker)!r}).write_text('called', encoding='utf-8')\n"
                "raise SystemExit(0)\n"
            )
            res_unauth = run_ring1_agy_cli(sandbox)  # type: ignore[arg-type]
            self.assertEqual(res_unauth["status"], "SKIPPED_UNCONFIGURED")
            self.assertEqual(res_unauth["error_category"], "agy_cli_unauthenticated")
            self.assertFalse(marker.exists())

            # 2. Authenticated + healthy `-p` response -> PASS.
            _write_fake_agy(
                "import sys\n"
                "if sys.argv[1:3] == ['login', '--status']:\n"
                "    raise SystemExit(0)\n"
                "print('OK')\n"
            )
            res_ok = run_ring1_agy_cli(sandbox)  # type: ignore[arg-type]
            self.assertEqual(res_ok["status"], "PASS")
            self.assertEqual(res_ok["http_status"], 200)
            self.assertIsNone(res_ok["error_category"])

            # 3. Authenticated + hanging `-p` -> structured FAIL (never uncaught TimeoutExpired).
            _write_fake_agy(
                "import sys, time\n"
                "if sys.argv[1:3] == ['login', '--status']:\n"
                "    raise SystemExit(0)\n"
                "time.sleep(5)\n"
            )
            res_timeout = run_ring1_agy_cli(sandbox, timeout_s=0.5)  # type: ignore[arg-type]
            self.assertEqual(res_timeout["status"], "FAIL")
            self.assertEqual(res_timeout["error_category"], "agy_cli_timeout")
            self.assertEqual(res_timeout["http_status"], 504)
            self.assertIs(res_timeout["checks"]["timed_out"], True)

            # 4. Hanging `agy login --status` -> structured FAIL (never uncaught TimeoutExpired).
            _write_fake_agy("import time\ntime.sleep(5)\n")
            res_auth_timeout = run_ring1_agy_cli(sandbox, auth_timeout_s=0.5)  # type: ignore[arg-type]
            self.assertEqual(res_auth_timeout["status"], "FAIL")
            self.assertEqual(res_auth_timeout["error_category"], "agy_cli_timeout")
            self.assertEqual(res_auth_timeout["http_status"], 504)
            self.assertIs(res_auth_timeout["checks"]["timed_out"], True)


if __name__ == "__main__":
    unittest.main()
