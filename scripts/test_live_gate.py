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

from e2e.live.probes import classify_http_outcome, select_provider_targets  # noqa: E402
from e2e.live.report import build_scorecard, render_summary_markdown  # noqa: E402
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
                {"id": "deepseek/deepseek-v4.1-flash", "prompt_per_m": 0.1, "coding_ready": True, "supports_tools": True},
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


if __name__ == "__main__":
    unittest.main()
