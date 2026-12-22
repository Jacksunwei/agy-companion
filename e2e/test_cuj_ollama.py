"""Ollama Cloud provider end-to-end opaque-box CUJs (`--suite cuj`).

Exercises the real compiled `agy-companion` binary (proxy, Sidecar Web UI,
`models`, and `doctor`) against hermetic loopback mock Ollama Native and mock
Gemini servers:
1. Sidecar `/_api/save_settings` (`0600` `auth/ollama.json` in `0700` `auth/`),
   redacted `/_api/get_settings`, non-blocking `/api/balance` refresh,
   `/_api/test_connection` (`{"provider": "ollama"}`), `429 Retry-After`
   cooldown persisted in `0600` `ollama-quota.db` across restarts, and `"clear"`.
2. Streaming (`gemma4:31b`, `gpt-oss:120b`) + unary `:generateContent`,
   `Authorization: Bearer <key>` isolation, `usage.db` / `/api/stats`
   `provider="ollama"` attribution, and mid-stream NDJSON error sanitization
   with stream abort and zero usage recording.
3. Parallel same-tool (`read_file`) call ID correlation and multi-turn
   `role: "tool"` flush order before trailing `role: "user"` text without
   leaking foreign `thoughtSignature` fields.
4. Tier 2 mid-chat `Ollama -> Gemini` `skip_thought_signature_validator` retry,
   `fetchAvailableModels` `M365..=M392` `(Ollama)` effort-variant and 1-slot
   injection with `M334..=M364` slot stability, `GET /v1beta/models`,
   `models --json`, and `doctor --json`.
"""

from __future__ import annotations

import contextlib
import http.client
import json
import os
import stat
import time
from pathlib import Path
from typing import Any

from harness import (
    E2ETestCase,
    find_free_port,
    http_raw_request,
    http_stream_request,
    open_usage_db_readonly,
    poll_stats,
    poll_usage_events,
    run_cli,
)
from mock_gemini import (
    CapturedRequest,
    JsonAction,
    NdjsonStreamAction,
    SseStreamAction,
    build_ndjson_bytes,
    build_sse_events,
)


def _sample_catalog() -> dict[str, Any]:
    return {
        "models": {
            "gemini-4-carbon-high": {
                "model": "MODEL_PLACEHOLDER_M427",
                "displayName": "Gemini 4 Carbon (High)",
                "thinkingLevel": 3,
            },
        },
        "defaultAgentModelId": "gemini-4-carbon-high",
        "agentModelSorts": [
            {
                "displayName": "Recommended",
                "groups": [
                    {
                        "displayName": "Google AI Pro",
                        "modelIds": ["gemini-4-carbon-high"],
                    }
                ],
            }
        ],
        "groupedModels": {
            "gemini-4-carbon": {
                "displayName": "Gemini 4 Carbon",
                "supportedThinkingLevels": [
                    {"thinkingSuffix": "high", "thinkingDisplayName": "High"}
                ],
            }
        },
    }


def _parse_sse_json_frames(raw_text: str) -> list[dict[str, Any]]:
    frames: list[dict[str, Any]] = []
    for block in raw_text.replace("\r\n", "\n").split("\n\n"):
        data_lines = [
            line[len("data:") :].strip()
            for line in block.splitlines()
            if line.startswith("data:")
        ]
        if not data_lines:
            continue
        joined = "\n".join(data_lines)
        if joined == "[DONE]":
            continue
        frames.append(json.loads(joined))
    return frames


class TestCujOllama(E2ETestCase):
    SUITE = "cuj"
    FEATURE = "OLLAMA"

    def test_cuj_ollama_settings_auth_balance_and_429_cooldown(self) -> None:
        """Sidecar save_settings persists 0600 auth/ollama.json, refreshes balance, honors 429 Retry-After cooldown across restarts, and clears cleanly."""
        self.require_binary()
        env = self.make_env()
        ol_key = "ol_e2e_secret_key_12345"
        balance_mode = "usd"

        mock = self.start_mock_gemini()

        def handler(req: CapturedRequest) -> Any:
            if req.path == "/api/balance":
                if (
                    req.header("authorization") != f"Bearer {ol_key}"
                    or req.header("x-goog-api-key") is not None
                    or "key" in req.query_params
                ):
                    return JsonAction(401, {"error": "unauthorized"})
                if balance_mode == "429":
                    return JsonAction(
                        429,
                        {"error": "rate limited"},
                        headers={"Retry-After": "300"},
                    )
                return JsonAction(
                    200,
                    {
                        "plan_tier": "pro",
                        "included": {
                            "balance_usd": 14.25,
                            "allowance_usd": 20.0,
                            "period": {
                                "from": "2026-12-01T00:00:00Z",
                                "until": "2027-01-01T00:00:00Z",
                            },
                        },
                        "purchased": {"balance_usd": 5.5},
                    },
                )
            return JsonAction(404, {"error": f"unexpected path {req.path}"})

        mock.set_handler(handler)

        proxy_port = find_free_port()
        cfg = env.write_config(env.make_config_dict(listen_port=proxy_port))

        ui1 = self.start_sidecar_ui(env, config_path=cfg)
        snap0 = ui1.call_tool("get_settings", {})["structuredContent"]
        self.assertIs(snap0["config"]["providers"]["ollama"]["api_key_configured"], False)
        self.assertIsNone(snap0.get("ollama_balance"))
        self.assertEqual(len(snap0.get("supported_ollama_models", [])), 12)
        supported_ol = {m["id"]: m for m in snap0.get("supported_ollama_models", [])}
        self.assertIn("deepseek-v4.1-flash", supported_ol)
        self.assertEqual(supported_ol["deepseek-v4.1-flash"]["display_name"], "DeepSeek V4.1 Flash")
        self.assertNotIn("deepseek-v4.1-flash:1214", supported_ol)
        self.assertNotIn("deepseek-v4.1-flash:1017", supported_ol)
        ol_default_enabled = snap0["config"]["providers"]["ollama"].get("enabled_models", [])
        self.assertIn("deepseek-v4.1-flash", ol_default_enabled)
        self.assertNotIn("deepseek-v4.1-flash:1214", ol_default_enabled)

        # Save Ollama key + loopback base_url via Sidecar API.
        ui1.save_settings_smart(ollama_api_key=ol_key, ollama_base_url=mock.base_url)

        auth_file = env.ollama_auth_path_for(cfg)
        self.assertTrue(auth_file.is_file(), "auth/ollama.json must exist after save_settings")
        self.assertEqual(json.loads(auth_file.read_text(encoding="utf-8"))["api_key"], ol_key)
        self.assertNotIn(ol_key, cfg.read_text(encoding="utf-8"))
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(auth_file.parent).st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(os.lstat(auth_file).st_mode), 0o600)

        # Poll /_api/get_settings until non-blocking background /api/balance refresh settles.
        deadline = time.monotonic() + 3.0
        snap_bal: dict[str, Any] = {}
        while time.monotonic() < deadline:
            snap_bal = ui1.call_tool("get_settings", {})["structuredContent"]
            bal = snap_bal.get("ollama_balance")
            if isinstance(bal, dict) and not bal.get("refreshing") and bal.get("snapshot") is not None:
                break
            time.sleep(0.02)

        self.assertNotIn(ol_key, json.dumps(snap_bal))
        ol_cfg = snap_bal["config"]["providers"]["ollama"]
        self.assertIs(ol_cfg["api_key_configured"], True)
        self.assertEqual(ol_cfg["api_key_hint"], "ol_e...2345")
        bal_obj = snap_bal["ollama_balance"]
        self.assertIsNotNone(bal_obj)
        self.assertIs(bal_obj["refreshing"], False)
        snap_data = bal_obj["snapshot"]
        self.assertEqual(snap_data["included"]["balance_usd"], 14.25)
        self.assertEqual(snap_data["included"]["allowance_usd"], 20.0)
        self.assertEqual(snap_data["purchased_balance_usd"], 5.5)
        self.assertEqual(snap_data["plan_tier"], "pro")

        # Explicit test_connection succeeds against mock /api/balance.
        tc_ok = ui1.call_tool("test_connection", {"provider": "ollama"})["structuredContent"]
        self.assertIs(tc_ok["ok"], True, f"test_connection failed: {tc_ok}")
        self.assertNotIn(ol_key, json.dumps(tc_ok))

        # Switch mock /api/balance to 429 Retry-After: 300; verify stale snapshot preserved & cooldown persisted.
        balance_mode = "429"
        tc_err = ui1.call_tool("test_connection", {"provider": "ollama"})["structuredContent"]
        self.assertIs(tc_err["ok"], False)
        self.assertIn("429", tc_err["message"])

        quota_db = env.usage_dir / "ollama-quota.db"
        self.assertTrue(quota_db.is_file(), "ollama-quota.db must exist")
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(quota_db).st_mode), 0o600)

        with contextlib.closing(open_usage_db_readonly(quota_db)) as conn:
            row = conn.execute(
                "SELECT included_balance_usd, purchased_balance_usd, plan_tier, "
                "last_error, last_attempt_at_ms, next_allowed_poll_at_ms "
                "FROM ollama_quota WHERE id = 1"
            ).fetchone()
        self.assertIsNotNone(row)
        assert row is not None
        self.assertEqual(row[0], 14.25)
        self.assertEqual(row[1], 5.5)
        self.assertEqual(row[2], "pro")
        self.assertTrue(row[3])
        self.assertGreaterEqual(int(row[5]) - int(row[4]), 290_000)

        # Restart SidecarUiClient on the same IsolatedEnv; cooldown must prevent upstream /api/balance calls.
        ui1.close()
        mock.clear_requests()
        ui2 = self.start_sidecar_ui(env, config_path=cfg)
        snap_restart = ui2.call_tool("get_settings", {})["structuredContent"]
        bal_restart = snap_restart["ollama_balance"]
        self.assertIs(bal_restart["refreshing"], False)
        self.assertTrue(bal_restart.get("last_error"))
        self.assertEqual(bal_restart["snapshot"]["included"]["balance_usd"], 14.25)
        self.assertEqual(
            [r for r in mock.requests if r.path == "/api/balance"],
            [],
            "Persisted 429 cooldown must suppress upstream /api/balance calls after restart",
        )

        # Clear key removes auth/ollama.json and resets api_key_configured & ollama_balance.
        ui2.save_settings_smart(clear_ollama_api_key=True)
        self.assertFalse(auth_file.exists(), "auth/ollama.json must be deleted on clear")
        snap_cleared = ui2.call_tool("get_settings", {})["structuredContent"]
        self.assertIs(snap_cleared["config"]["providers"]["ollama"]["api_key_configured"], False)
        self.assertIsNone(snap_cleared.get("ollama_balance"))

    def test_cuj_ollama_streaming_colon_tag_gpt_oss_and_midstream_ndjson_error(self) -> None:
        """Streaming gemma4:31b & gpt-oss:120b + unary gemma4:31b record provider='ollama'; mid-stream NDJSON error sanitizes 502 and skips usage recording."""
        self.require_binary()
        env = self.make_env()
        ol_key = "ol_e2e_stream_key_9876"

        mock = self.start_mock_gemini()

        def handler(req: CapturedRequest) -> Any:
            if req.path == "/api/chat":
                if (
                    req.header("authorization") != f"Bearer {ol_key}"
                    or req.header("x-goog-api-key") is not None
                    or "key" in req.query_params
                ):
                    return JsonAction(401, {"error": "unauthorized"})
                payload = json.loads(req.body.decode("utf-8"))
                model_name = payload["model"]
                body_text = req.body.decode("utf-8")
                if "ERR_TRIGGER" in body_text:
                    c1 = build_ndjson_bytes(
                        [
                            {
                                "model": model_name,
                                "message": {"role": "assistant", "content": "partial "},
                                "done": False,
                            }
                        ]
                    )
                    c2 = build_ndjson_bytes([{"error": "secret_upstream_trace"}])
                    return NdjsonStreamAction(chunks=[c1, c2], status=200)
                if payload.get("stream") is False:
                    return JsonAction(
                        200,
                        {
                            "model": model_name,
                            "message": {"role": "assistant", "content": "unary ok"},
                            "done": True,
                            "done_reason": "stop",
                            "prompt_eval_count": 20,
                            "eval_count": 5,
                        },
                    )
                c1 = build_ndjson_bytes(
                    [
                        {
                            "model": model_name,
                            "message": {"role": "assistant", "thinking": "step 1"},
                            "done": False,
                        }
                    ]
                )
                c2 = build_ndjson_bytes(
                    [
                        {
                            "model": model_name,
                            "message": {"role": "assistant", "content": f"hello {model_name}"},
                            "done": False,
                        },
                        {
                            "model": model_name,
                            "message": {"role": "assistant", "content": ""},
                            "done": True,
                            "done_reason": "stop",
                            "prompt_eval_count": 120,
                            "prompt_eval_cached_count": 40,
                            "eval_count": 30,
                        },
                    ]
                )
                return NdjsonStreamAction(chunks=[c1, c2], status=200)
            return JsonAction(404, {"error": f"unexpected path {req.path}"})

        mock.set_handler(handler)

        port = find_free_port()
        cfg = env.write_config(
            env.make_config_dict(
                listen_port=port,
                ollama_base_url=mock.base_url,
                ollama_enabled_models=[
                    "kimi-k3.1-pro",
                    "muse-spark-open",
                    "hy4",
                    "mimo-v2.6-pro",
                    "gemma4:31b",
                    "gpt-oss:120b",
                ],
            )
        )
        env.write_ollama_auth(ol_key, config_path=cfg)
        proxy = self.start_proxy(env, config_path=cfg, port=port)

        # 1. Colon-tagged gemma4:31b streaming with 1-slot sentinel {includeThoughts: true, thinkingBudget: 0} -> think: true.
        r1 = http_raw_request(
            "127.0.0.1",
            proxy.port,
            "POST",
            "/v1beta/models/gemma4:31b:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {
                    "contents": [{"role": "user", "parts": [{"text": "Hi gemma"}]}],
                    "generationConfig": {
                        "thinkingConfig": {"includeThoughts": True, "thinkingBudget": 0}
                    },
                }
            ).encode("utf-8"),
        )
        self.assertEqual(r1.status, 200, r1.text)
        frames1 = _parse_sse_json_frames(r1.text)
        self.assertTrue(any(p.get("thought") is True for f in frames1 for p in f.get("candidates", [{}])[0].get("content", {}).get("parts", [])))
        self.assertIn("hello gemma4:31b", r1.text)
        self.assertEqual(frames1[-1]["candidates"][0]["finishReason"], "STOP")
        self.assertTrue(frames1[-1]["responseId"].startswith("agyc-ollama-"))
        self.assertEqual(frames1[-1]["usageMetadata"]["promptTokenCount"], 120)
        self.assertEqual(frames1[-1]["usageMetadata"]["cachedContentTokenCount"], 40)
        self.assertEqual(frames1[-1]["usageMetadata"]["candidatesTokenCount"], 30)

        req1_json = json.loads(mock.requests[0].body.decode("utf-8"))
        self.assertEqual(req1_json["model"], "gemma4:31b")
        self.assertIs(req1_json["think"], True)
        self.assertIs(req1_json["stream"], True)

        # 2. Colon-tagged gpt-oss:120b streaming with thinkingLevel: XHIGH -> think: "high".
        r2 = http_raw_request(
            "127.0.0.1",
            proxy.port,
            "POST",
            "/v1beta/models/gpt-oss:120b:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {
                    "contents": [{"role": "user", "parts": [{"text": "Hi gpt-oss"}]}],
                    "generationConfig": {"thinkingConfig": {"thinkingLevel": "XHIGH"}},
                }
            ).encode("utf-8"),
        )
        self.assertEqual(r2.status, 200, r2.text)
        self.assertIn("hello gpt-oss:120b", r2.text)
        req2_json = json.loads(mock.requests[1].body.decode("utf-8"))
        self.assertEqual(req2_json["model"], "gpt-oss:120b")
        self.assertEqual(req2_json["think"], "high")

        # 2b. Effort dispatch end-to-end: MAX (string + 6) -> "max", XHIGH (string + 7) -> "xhigh".
        effort_cases = [
            ("kimi-k3.1-pro", "MAX", "max"),
            ("kimi-k3.1-pro", 6, "max"),
            ("muse-spark-open", "XHIGH", "xhigh"),
            ("muse-spark-open", 7, "xhigh"),
        ]
        for model_id, level_val, expected_think in effort_cases:
            resp = http_raw_request(
                "127.0.0.1",
                proxy.port,
                "POST",
                f"/v1beta/models/{model_id}:streamGenerateContent?alt=sse",
                headers={"Content-Type": "application/json"},
                body=json.dumps(
                    {
                        "contents": [{"role": "user", "parts": [{"text": f"Hi {model_id}"}]}],
                        "generationConfig": {
                            "thinkingConfig": {"includeThoughts": True, "thinkingLevel": level_val}
                        },
                    }
                ).encode("utf-8"),
            )
            self.assertEqual(resp.status, 200, resp.text)
            req_json = json.loads(mock.requests[-1].body.decode("utf-8"))
            self.assertEqual(req_json["model"], model_id)
            self.assertEqual(req_json["think"], expected_think)

        # 2c. Boolean-thinking On/Off wire dispatch across all 3 Bool models:
        # On ({includeThoughts: true, thinkingBudget: 0}) -> think: true;
        # Off ({thinkingBudget: 0}) -> think: false (including hy4 & mimo-v2.6-pro whose upstream default is true).
        bool_cases = [
            ("gemma4:31b", {"thinkingBudget": 0}, False),
            ("hy4", {"includeThoughts": True, "thinkingBudget": 0}, True),
            ("hy4", {"thinkingBudget": 0}, False),
            ("mimo-v2.6-pro", {"includeThoughts": True, "thinkingBudget": 0}, True),
            ("mimo-v2.6-pro", {"thinkingBudget": 0}, False),
        ]
        for model_id, thinking_cfg, expected_think in bool_cases:
            resp = http_raw_request(
                "127.0.0.1",
                proxy.port,
                "POST",
                f"/v1beta/models/{model_id}:streamGenerateContent?alt=sse",
                headers={"Content-Type": "application/json"},
                body=json.dumps(
                    {
                        "contents": [{"role": "user", "parts": [{"text": f"Bool {model_id}"}]}],
                        "generationConfig": {"thinkingConfig": thinking_cfg},
                    }
                ).encode("utf-8"),
            )
            self.assertEqual(resp.status, 200, resp.text)
            req_json = json.loads(mock.requests[-1].body.decode("utf-8"))
            self.assertEqual(req_json["model"], model_id)
            self.assertIs(
                req_json.get("think"),
                expected_think,
                f"{model_id} with {thinking_cfg} must emit think={expected_think!r}",
            )

        # 3. Unary gemma4:31b:generateContent.
        r3 = http_raw_request(
            "127.0.0.1",
            proxy.port,
            "POST",
            "/v1beta/models/gemma4:31b:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {"contents": [{"role": "user", "parts": [{"text": "Unary hi"}]}]}
            ).encode("utf-8"),
        )
        self.assertEqual(r3.status, 200, r3.text)
        r3_json = r3.json()
        self.assertEqual(r3_json["candidates"][0]["content"]["parts"][0]["text"], "unary ok")
        self.assertTrue(r3_json["responseId"].startswith("agyc-ollama-"))
        req3_json = json.loads(mock.requests[-1].body.decode("utf-8"))
        self.assertIs(req3_json["stream"], False)

        # Verify usage.db & /api/stats record provider="ollama" & cached_tokens accurately.
        _files, events = poll_usage_events(env.usage_dir, min_count=12, timeout=5.0, interval=0.02)
        self.assertEqual(len(events), 12)
        self.assertTrue(all(e["provider"] == "ollama" for e in events), f"unexpected providers: {events}")
        self.assertEqual(
            [e["model"] for e in events],
            [
                "gemma4:31b",
                "gpt-oss:120b",
                "kimi-k3.1-pro",
                "kimi-k3.1-pro",
                "muse-spark-open",
                "muse-spark-open",
                "gemma4:31b",
                "hy4",
                "hy4",
                "mimo-v2.6-pro",
                "mimo-v2.6-pro",
                "gemma4:31b",
            ],
        )
        self.assertEqual(
            [e["cached_tokens"] for e in events],
            [40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 0],
        )
        stats = poll_stats(proxy.port, min_requests=12, timeout=5.0, interval=0.02)
        self.assertEqual(stats["usage"]["requests"], 12)
        self.assertEqual(stats["usage"]["cached_tokens"], 440)
        self.assertTrue(all(row["provider"] == "ollama" for row in stats["by_model"]))

        # 4. Mid-stream NDJSON error inside HTTP 200 emits sanitized 502 SSE frame and skips usage recording.
        chunks: list[bytes] = []
        with http_stream_request(
            "127.0.0.1",
            proxy.port,
            "POST",
            "/v1beta/models/gemma4:31b:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {"contents": [{"role": "user", "parts": [{"text": "ERR_TRIGGER"}]}]}
            ).encode("utf-8"),
        ) as stream_resp:
            self.assertEqual(stream_resp.status, 200)
            try:
                for chunk, _ts in stream_resp.iter_chunks():
                    chunks.append(chunk)
            except http.client.IncompleteRead as exc:
                if exc.partial:
                    chunks.append(exc.partial)

        err_sse_text = b"".join(chunks).decode("utf-8", errors="replace")
        self.assertIn("partial ", err_sse_text)
        self.assertIn("Ollama upstream service error", err_sse_text)
        self.assertIn('"code":502', err_sse_text.replace(" ", ""))
        self.assertNotIn("secret_upstream_trace", err_sse_text)

        # Verify 0 new rows added to usage.db and /api/stats unchanged.
        time.sleep(0.05)
        self.assertEqual(len(env.read_usage_events()), 12)
        stats_after = http_raw_request("127.0.0.1", proxy.port, "GET", "/api/stats").json()
        self.assertEqual(stats_after["usage"]["requests"], 12)
        self.assertEqual(stats_after["usage"]["cached_tokens"], 440)

    def test_cuj_ollama_parallel_same_tool_calls_and_tool_flush_order(self) -> None:
        """Parallel same-tool calls get distinct IDs; multi-turn replay strips foreign signatures and flushes role=tool before role=user text."""
        self.require_binary()
        env = self.make_env()
        ol_key = "ol_e2e_tools_key_4567"

        mock = self.start_mock_gemini()
        chat_turn = 0

        def handler(req: CapturedRequest) -> Any:
            nonlocal chat_turn
            if req.path == "/api/chat":
                chat_turn += 1
                if chat_turn == 1:
                    c1 = build_ndjson_bytes(
                        [
                            {
                                "model": "kimi-k3.1-pro",
                                "message": {
                                    "role": "assistant",
                                    "tool_calls": [
                                        {"function": {"name": "read_file", "arguments": {"path": "a.txt"}}},
                                        {"function": {"name": "read_file", "arguments": {"path": "b.txt"}}},
                                    ],
                                },
                                "done": False,
                            },
                            {
                                "model": "kimi-k3.1-pro",
                                "message": {"role": "assistant", "content": ""},
                                "done": True,
                                "done_reason": "stop",
                                "prompt_eval_count": 50,
                                "eval_count": 20,
                            },
                        ]
                    )
                    return NdjsonStreamAction(chunks=[c1], status=200)
                c2 = build_ndjson_bytes(
                    [
                        {
                            "model": "kimi-k3.1-pro",
                            "message": {"role": "assistant", "content": "Both files match."},
                            "done": True,
                            "done_reason": "stop",
                            "prompt_eval_count": 80,
                            "eval_count": 10,
                        }
                    ]
                )
                return NdjsonStreamAction(chunks=[c2], status=200)
            return JsonAction(404, {"error": f"unexpected path {req.path}"})

        mock.set_handler(handler)

        port = find_free_port()
        cfg = env.write_config(
            env.make_config_dict(
                listen_port=port,
                ollama_base_url=mock.base_url,
            )
        )
        env.write_ollama_auth(ol_key, config_path=cfg)
        proxy = self.start_proxy(env, config_path=cfg, port=port)

        # Turn 1: Receive two parallel same-name read_file tool calls without upstream IDs.
        r1 = http_raw_request(
            "127.0.0.1",
            proxy.port,
            "POST",
            "/v1beta/models/kimi-k3.1-pro:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {
                    "contents": [{"role": "user", "parts": [{"text": "Read a.txt and b.txt"}]}],
                    "tools": [
                        {
                            "functionDeclarations": [
                                {
                                    "name": "read_file",
                                    "parameters": {
                                        "type": "object",
                                        "properties": {"path": {"type": "string"}},
                                    },
                                }
                            ]
                        }
                    ],
                }
            ).encode("utf-8"),
        )
        self.assertEqual(r1.status, 200, r1.text)
        fc_parts = [
            p["functionCall"]
            for frame in _parse_sse_json_frames(r1.text)
            for p in frame.get("candidates", [{}])[0].get("content", {}).get("parts", [])
            if "functionCall" in p
        ]
        self.assertEqual(len(fc_parts), 2, f"Expected 2 functionCall parts: {fc_parts}")
        self.assertEqual(fc_parts[0]["id"], "call_ollama_1")
        self.assertEqual(fc_parts[1]["id"], "call_ollama_2")
        self.assertEqual(fc_parts[0]["name"], "read_file")
        self.assertEqual(fc_parts[1]["name"], "read_file")

        # Turn 2: Multi-turn replay with foreign thoughtSignature + mixed user turn (preface, 2 functionResponses, trailing text).
        r2 = http_raw_request(
            "127.0.0.1",
            proxy.port,
            "POST",
            "/v1beta/models/kimi-k3.1-pro:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {
                    "contents": [
                        {"role": "user", "parts": [{"text": "Read a.txt and b.txt"}]},
                        {
                            "role": "model",
                            "parts": [
                                {"thought": True, "text": "checking both"},
                                {
                                    "functionCall": {
                                        "id": fc_parts[0]["id"],
                                        "name": "read_file",
                                        "args": {"path": "a.txt"},
                                    },
                                    "thoughtSignature": "foreign_sig_should_strip",
                                },
                                {
                                    "functionCall": {
                                        "id": fc_parts[1]["id"],
                                        "name": "read_file",
                                        "args": {"path": "b.txt"},
                                    }
                                },
                            ],
                        },
                        {
                            "role": "user",
                            "parts": [
                                {"text": "Preface context"},
                                {
                                    "functionResponse": {
                                        "id": fc_parts[0]["id"],
                                        "name": "read_file",
                                        "response": {"content": "alpha"},
                                    }
                                },
                                {
                                    "functionResponse": {
                                        "id": fc_parts[1]["id"],
                                        "name": "read_file",
                                        "response": {"content": "beta"},
                                    }
                                },
                                {"text": "Trailing instruction"},
                            ],
                        },
                    ]
                }
            ).encode("utf-8"),
        )
        self.assertEqual(r2.status, 200, r2.text)
        self.assertIn("Both files match.", r2.text)

        req2_raw = mock.requests[1].body.decode("utf-8")
        self.assertNotIn("thoughtSignature", req2_raw)
        self.assertNotIn("thought_signature", req2_raw)
        self.assertNotIn("foreign_sig_should_strip", req2_raw)

        msgs = json.loads(req2_raw)["messages"]
        self.assertEqual(
            [m["role"] for m in msgs],
            ["user", "assistant", "tool", "tool", "user"],
            f"Unexpected message flush order: {msgs}",
        )
        self.assertEqual(msgs[1]["thinking"], "checking both")
        self.assertEqual(len(msgs[1]["tool_calls"]), 2)
        self.assertEqual(msgs[2]["tool_name"], "read_file")
        self.assertEqual(msgs[3]["tool_name"], "read_file")
        self.assertTrue(msgs[2].get("tool_call_id"))
        self.assertTrue(msgs[3].get("tool_call_id"))
        self.assertNotEqual(msgs[2]["tool_call_id"], msgs[3]["tool_call_id"])
        self.assertIn("Preface context", msgs[4]["content"])
        self.assertIn("Trailing instruction", msgs[4]["content"])

    def test_cuj_ollama_tier2_midchat_switch_and_discovery(self) -> None:
        """Tier 2 unsigned Ollama->Gemini proactive normalization injects skip_thought_signature_validator on first attempt; fetchAvailableModels pins M365+, and v1beta/models + models --json + doctor --json report Ollama."""
        binary = self.require_binary()
        env = self.make_env()
        gemini_key = "test-gemini-e2e-key-01"
        ol_key = "ol_e2e_tier2_key_0001"

        mock_gemini = self.start_mock_gemini(expected_api_key=gemini_key)
        mock_ollama = self.start_mock_gemini()

        def gemini_handler(req: CapturedRequest) -> Any:
            if ":fetchAvailableModels" in req.path:
                return JsonAction(200, _sample_catalog())
            if req.path.startswith("/v1beta/models/gemini-4-hydrogen:streamGenerateContent"):
                body_str = req.body.decode("utf-8")
                if "skip_thought_signature_validator" not in body_str:
                    return JsonAction(
                        400,
                        {
                            "error": {
                                "code": 400,
                                "message": "Function call is missing a thought_signature in the request.",
                                "status": "INVALID_ARGUMENT",
                            }
                        },
                    )
                return SseStreamAction(
                    chunks=[
                        build_sse_events(
                            [
                                {
                                    "candidates": [
                                        {
                                            "content": {
                                                "role": "model",
                                                "parts": [{"text": "Switched to Gemini"}],
                                            },
                                            "finishReason": "STOP",
                                        }
                                    ],
                                    "usageMetadata": {
                                        "promptTokenCount": 40,
                                        "candidatesTokenCount": 8,
                                        "totalTokenCount": 48,
                                    },
                                }
                            ]
                        )
                    ],
                    status=200,
                )
            return None

        mock_gemini.set_handler(gemini_handler)
        mock_ollama.set_handler(
            lambda req: JsonAction(404, {"error": f"unexpected ollama hit: {req.path}"})
        )

        port = find_free_port()
        cfg = env.write_config(
            env.make_config_dict(
                listen_port=port,
                base_url=mock_gemini.base_url,
                cloudcode_upstream_url=mock_gemini.base_url,
                ollama_base_url=mock_ollama.base_url,
                enabled_models=["gemini-helium", "gemini-4-hydrogen"],
            )
        )
        env.write_gemini_auth(gemini_key, config_path=cfg)
        env.write_ollama_auth(ol_key, config_path=cfg)
        proxy = self.start_proxy(env, config_path=cfg, port=port)

        # 1. Tier 2 mid-chat Ollama -> Gemini unsigned tool turn injects sentinel proactively on Attempt 1.
        switch_resp = http_raw_request(
            "127.0.0.1",
            proxy.port,
            "POST",
            "/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {
                    "contents": [
                        {"role": "user", "parts": [{"text": "Inspect file"}]},
                        {
                            "role": "model",
                            "parts": [
                                {
                                    "functionCall": {
                                        "id": "call_ollama_1",
                                        "name": "read_file",
                                        "args": {"path": "foo.txt"},
                                    }
                                }
                            ],
                        },
                        {
                            "role": "user",
                            "parts": [
                                {
                                    "functionResponse": {
                                        "id": "call_ollama_1",
                                        "name": "read_file",
                                        "response": {"content": "hello"},
                                    }
                                }
                            ],
                        },
                    ]
                }
            ).encode("utf-8"),
        )
        self.assertEqual(switch_resp.status, 200, switch_resp.text)
        self.assertIn("Switched to Gemini", switch_resp.text)

        gemini_stream_reqs = [
            r
            for r in mock_gemini.requests
            if r.path.startswith("/v1beta/models/gemini-4-hydrogen:streamGenerateContent")
        ]
        self.assertEqual(len(gemini_stream_reqs), 1)
        attempt1_json = json.loads(gemini_stream_reqs[0].body.decode("utf-8"))
        self.assertEqual(
            attempt1_json["contents"][1]["parts"][0].get("thoughtSignature"),
            "skip_thought_signature_validator",
        )
        self.assertEqual(mock_ollama.requests, [])

        # 2. POST /v1internal:fetchAvailableModels pins M365..=M392 while keeping M334..=M364 untouched.
        cat_resp = http_raw_request(
            "127.0.0.1",
            proxy.port,
            "POST",
            "/v1internal:fetchAvailableModels",
            headers={"Content-Type": "application/json", "Authorization": "Bearer tier2-cat"},
            body=b"{}",
        )
        self.assertEqual(cat_resp.status, 200, cat_resp.text)
        cat = cat_resp.json()
        models_map = cat["models"]
        self.assertEqual(models_map["companion/kimi-k3.1-pro-max"]["model"], "MODEL_PLACEHOLDER_M365")
        self.assertEqual(
            models_map["companion/kimi-k3.1-pro-max"]["displayName"],
            "Kimi K3.1 Pro (Ollama) (Max)",
        )
        self.assertEqual(models_map["companion/kimi-k3.1-pro-max"]["thinkingLevel"], 6)
        self.assertIs(models_map["companion/kimi-k3.1-pro-max"]["supportsThoughtCirculation"], True)
        self.assertEqual(models_map["companion/kimi-k3.1-pro-low"]["model"], "MODEL_PLACEHOLDER_M377")
        self.assertEqual(
            models_map["companion/kimi-k3.1-pro-low"]["displayName"],
            "Kimi K3.1 Pro (Ollama) (Low)",
        )
        self.assertEqual(models_map["companion/kimi-k3.1-pro-low"]["thinkingLevel"], 1)
        self.assertEqual(models_map["companion/glm-5.3-max"]["model"], "MODEL_PLACEHOLDER_M366")
        self.assertEqual(models_map["companion/glm-5.3-max"]["displayName"], "GLM-5.3 (Ollama) (Max)")
        self.assertEqual(models_map["companion/glm-5.3-max"]["thinkingLevel"], 6)
        self.assertNotIn("companion/gemma4:31b", models_map)
        self.assertEqual(models_map["companion/gemma4:31b-on"]["model"], "MODEL_PLACEHOLDER_M375")
        self.assertEqual(models_map["companion/gemma4:31b-on"]["displayName"], "Gemma 4 31B (Ollama) (On)")
        self.assertIs(models_map["companion/gemma4:31b-on"]["supportsThinking"], True)
        self.assertIs(models_map["companion/gemma4:31b-on"]["supportsThoughtCirculation"], True)
        self.assertNotIn("thinkingLevel", models_map["companion/gemma4:31b-on"])
        self.assertEqual(models_map["companion/gemma4:31b-off"]["model"], "MODEL_PLACEHOLDER_M395")
        self.assertEqual(models_map["companion/gemma4:31b-off"]["displayName"], "Gemma 4 31B (Ollama) (Off)")
        self.assertIs(models_map["companion/gemma4:31b-off"]["supportsThinking"], False)
        self.assertNotIn("supportsThoughtCirculation", models_map["companion/gemma4:31b-off"])
        self.assertNotIn("thinkingLevel", models_map["companion/gemma4:31b-off"])

        grouped = cat["groupedModels"]
        self.assertEqual(grouped["companion/kimi-k3.1-pro"]["defaultThinkingSuffix"], "max")
        self.assertEqual(grouped["companion/glm-5.3"]["defaultThinkingSuffix"], "max")
        self.assertEqual(grouped["companion/gemma4:31b"]["defaultThinkingSuffix"], "off")
        self.assertEqual(models_map["companion/kimi-k3.1-pro-off"]["model"], "MODEL_PLACEHOLDER_M1100")
        self.assertEqual(models_map["companion/deepseek-v4.1-flash-off"]["model"], "MODEL_PLACEHOLDER_M1101")
        self.assertEqual(
            grouped["companion/gemma4:31b"]["supportedThinkingLevels"],
            [
                {"thinkingSuffix": "off", "thinkingDisplayName": "Off"},
                {"thinkingSuffix": "on", "thinkingDisplayName": "On"},
            ],
        )
        self.assertNotIn("iconDetails", grouped["companion/kimi-k3.1-pro"])
        self.assertNotIn("iconDetails", grouped["companion/glm-5.3"])
        self.assertNotIn("iconDetails", grouped["companion/gemma4:31b"])
        self.assertNotIn("iconDetails", models_map["gemini-4-carbon-high"])

        def _assert_svg_data_uri(uri_val: Any) -> str:
            self.assertIsInstance(uri_val, str)
            assert isinstance(uri_val, str)
            self.assertTrue(uri_val.startswith("data:image/svg+xml;utf8,"))
            self.assertFalse(any(ch.isspace() for ch in uri_val))
            self.assertFalse(any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in uri_val))
            self.assertNotIn("#", uri_val)
            self.assertNotIn("?", uri_val)
            return uri_val

        self.assertEqual(models_map["companion/gemini-4-hydrogen-low"]["model"], "MODEL_PLACEHOLDER_M334")
        self.assertEqual(models_map["companion/gemini-helium-low"]["model"], "MODEL_PLACEHOLDER_M1000")
        gemini_icon = models_map["companion/gemini-helium-low"]["iconDetails"]
        _assert_svg_data_uri(gemini_icon["uri"])
        self.assertNotIn("darkUri", gemini_icon)

        for dual_key in (
            "companion/kimi-k3.1-pro-max",
            "companion/glm-5.3-max",
            "companion/gemma4:31b-on",
            "companion/gemma4:31b-off",
        ):
            dual_icon = models_map[dual_key]["iconDetails"]
            light_u = _assert_svg_data_uri(dual_icon["uri"])
            dark_u = _assert_svg_data_uri(dual_icon["darkUri"])
            self.assertNotEqual(light_u, dark_u)

        self.assertNotIn("companion/deepseek-v4.1-flash:1214-high", models_map)
        self.assertNotIn("companion/deepseek-v4.1-flash:1017-high", models_map)
        self.assertEqual(grouped["companion/deepseek-v4.1-flash"]["displayName"], "DeepSeek V4.1 Flash (Ollama)")
        self.assertEqual(grouped["companion/deepseek-v4.1-flash"]["defaultThinkingSuffix"], "high")
        ds_high = models_map["companion/deepseek-v4.1-flash-high"]
        self.assertEqual(ds_high["model"], "MODEL_PLACEHOLDER_M372")
        self.assertEqual(ds_high["modelUrl"], "gemini-api://ollama--deepseek-v4.1-flash~ehigh")
        self.assertEqual(ds_high["displayName"], "DeepSeek V4.1 Flash (Ollama) (High)")
        for single_key in ("companion/deepseek-v4.1-flash-high",):
            single_icon = models_map[single_key]["iconDetails"]
            _assert_svg_data_uri(single_icon["uri"])
            self.assertNotIn("darkUri", single_icon)
        codex_range = {f"MODEL_PLACEHOLDER_M{i}" for i in range(351, 365)}
        self.assertFalse(
            any(v.get("model") in codex_range for v in models_map.values()),
            "Codex M351..=M364 slots must not be injected when Codex is unauthenticated",
        )
        sort_ids = cat["agentModelSorts"][0]["groups"][0]["modelIds"]
        for key in (
            "companion/kimi-k3.1-pro-max",
            "companion/kimi-k3.1-pro-low",
            "companion/glm-5.3-max",
            "companion/gemma4:31b-off",
            "companion/gemma4:31b-on",
        ):
            self.assertIn(key, sort_ids)

        # 3. GET /v1beta/models lists enabled Ollama models.
        v1_models_resp = http_raw_request("127.0.0.1", proxy.port, "GET", "/v1beta/models")
        self.assertEqual(v1_models_resp.status, 200, v1_models_resp.text)
        v1_names = {
            m["name"]
            for m in v1_models_resp.json().get("models", [])
            if isinstance(m, dict) and isinstance(m.get("name"), str)
        }
        self.assertTrue(
            {
                "models/kimi-k3.1-pro",
                "models/glm-5.3",
                "models/gemma4:31b",
                "models/deepseek-v4.1-flash",
            }.issubset(v1_names),
            f"Missing Ollama models in /v1beta/models: {sorted(v1_names)}",
        )
        self.assertNotIn("models/deepseek-v4.1-flash:1214", v1_names)
        self.assertNotIn("models/deepseek-v4.1-flash:1017", v1_names)

        # 4. CLI `models --json` & `doctor --json` report Ollama cleanly without leaking secret.
        cli_env = env.build_env()
        models_cli = run_cli(
            [str(binary), "models", "--json", "--config", str(cfg), "--port", str(proxy.port)],
            env=cli_env,
        )
        self.assertEqual(models_cli.returncode, 0, models_cli.stderr)
        custom_urls = {
            item["modelName"]
            for item in models_cli.json_stdout()["customModelsConfig"]["customModels"]
        }
        self.assertIn(f"gemini-api://http://127.0.0.1:{proxy.port}/models/ollama--gemma4~c31b", custom_urls)
        self.assertIn(f"gemini-api://http://127.0.0.1:{proxy.port}/models/ollama--kimi-k3.1-pro", custom_urls)
        self.assertIn(f"gemini-api://http://127.0.0.1:{proxy.port}/models/ollama--deepseek-v4.1-flash", custom_urls)
        self.assertNotIn(f"gemini-api://http://127.0.0.1:{proxy.port}/models/ollama--deepseek-v4.1-flash~c1214", custom_urls)

        doctor_cli = run_cli(
            [str(binary), "doctor", "--json", "--config", str(cfg)],
            env=cli_env,
        )
        self.assertEqual(doctor_cli.returncode, 0, doctor_cli.stderr)
        doc = doctor_cli.json_stdout()
        self.assertIs(doc["ok"], True, doc)
        checks_by_name = {c["name"]: c for c in doc["checks"]}
        self.assertEqual(checks_by_name["auth_ollama"]["status"], "pass")
        self.assertEqual(checks_by_name["provider_auth"]["status"], "pass")
        self.assertIn("Ollama", checks_by_name["provider_auth"]["message"])
        self.assertNotIn(ol_key, doctor_cli.stdout)
        self.assertNotIn(gemini_key, doctor_cli.stdout)

    def test_cuj_ollama_deepseek_canonical_alias_and_legacy_migration(self) -> None:
        """Legacy DeepSeek snapshot IDs (:1017 + :1214) migrate and deduplicate to canonical deepseek-v4.1-flash in config/settings while upstream and usage.db record deepseek-v4.1-flash:1214."""
        self.require_binary()
        env = self.make_env()
        ol_key = "ol_e2e_ds_alias_key_1234"
        mock = self.start_mock_gemini()

        def handler(req: CapturedRequest) -> Any:
            if req.path == "/api/chat":
                if req.header("authorization") != f"Bearer {ol_key}":
                    return JsonAction(401, {"error": "unauthorized"})
                payload = json.loads(req.body.decode("utf-8"))
                model_name = payload["model"]
                if payload.get("stream") is False:
                    return JsonAction(
                        200,
                        {
                            "model": model_name,
                            "message": {"role": "assistant", "content": f"unary {model_name}"},
                            "done": True,
                            "done_reason": "stop",
                            "prompt_eval_count": 30,
                            "eval_count": 6,
                        },
                    )
                c1 = build_ndjson_bytes(
                    [
                        {
                            "model": model_name,
                            "message": {"role": "assistant", "content": f"stream {model_name}"},
                            "done": False,
                        },
                        {
                            "model": model_name,
                            "message": {"role": "assistant", "content": ""},
                            "done": True,
                            "done_reason": "stop",
                            "prompt_eval_count": 40,
                            "eval_count": 10,
                        },
                    ]
                )
                return NdjsonStreamAction(chunks=[c1], status=200)
            return JsonAction(404, {"error": f"unexpected path {req.path}"})

        mock.set_handler(handler)

        proxy_port = find_free_port()
        sidecar_port = find_free_port()
        while sidecar_port == proxy_port:
            sidecar_port = find_free_port()
        token = "e2e-ollama-ds-token"

        cfg = env.write_config(
            env.make_config_dict(
                listen_port=proxy_port,
                ollama_base_url=mock.base_url,
                ollama_default_model="deepseek-v4.1-flash:1017",
                ollama_enabled_models=[
                    "deepseek-v4.1-flash:1017",
                    "deepseek-v4.1-flash:1214",
                    "gemma4:31b",
                ],
            )
        )
        env.write_ollama_auth(ol_key, config_path=cfg)
        self.start_proxy(
            env,
            config_path=cfg,
            port=proxy_port,
            extra_env={
                "ANTIGRAVITY_SIDECAR_WEB_PORT": str(sidecar_port),
                "ANTIGRAVITY_SIDECAR_UI_TOKEN": token,
            },
        )

        # Wait for sidecar UI HTTP readiness.
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            try:
                if http_raw_request("127.0.0.1", sidecar_port, "GET", "/", timeout=1.0).status == 200:
                    break
            except OSError:
                pass
            time.sleep(0.02)

        sidecar_headers = {
            "Content-Type": "application/json",
            "X-Sidecar-Token": token,
        }
        snap = http_raw_request(
            "127.0.0.1",
            sidecar_port,
            "POST",
            "/_api/get_settings",
            headers=sidecar_headers,
            body=b"{}",
        ).json()
        ol_cfg = snap["config"]["providers"]["ollama"]
        self.assertEqual(ol_cfg["default_model"], "deepseek-v4.1-flash")
        self.assertEqual(ol_cfg["enabled_models"], ["deepseek-v4.1-flash", "gemma4:31b"])

        # Saving settings persists canonical deduplicated IDs back to config.json.
        save_resp = http_raw_request(
            "127.0.0.1",
            sidecar_port,
            "POST",
            "/_api/save_settings",
            headers=sidecar_headers,
            body=json.dumps({"providers": {"ollama": {"base_url": mock.base_url}}}).encode("utf-8"),
        )
        self.assertEqual(save_resp.status, 200, save_resp.text)
        saved_cfg = json.loads(cfg.read_text(encoding="utf-8"))
        self.assertEqual(saved_cfg["providers"]["ollama"]["default_model"], "deepseek-v4.1-flash")
        self.assertEqual(saved_cfg["providers"]["ollama"]["enabled_models"], ["deepseek-v4.1-flash", "gemma4:31b"])

        # Both canonical slug and legacy cached :1017 slug resolve to latest concrete deepseek-v4.1-flash:1214 upstream.
        r_canon = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/ollama--deepseek-v4.1-flash~ehigh:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "Hi canonical"}]}]}).encode("utf-8"),
        )
        self.assertEqual(r_canon.status, 200, r_canon.text)
        self.assertIn("stream deepseek-v4.1-flash:1214", r_canon.text)

        r_legacy = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/ollama--deepseek-v4.1-flash~c1017~elow:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "Hi legacy"}]}]}).encode("utf-8"),
        )
        self.assertEqual(r_legacy.status, 200, r_legacy.text)
        self.assertIn("unary deepseek-v4.1-flash:1214", r_legacy.text)

        chat_reqs = [r for r in mock.requests if r.path == "/api/chat"]
        self.assertEqual(len(chat_reqs), 2)
        req_canon = json.loads(chat_reqs[0].body.decode("utf-8"))
        req_legacy = json.loads(chat_reqs[1].body.decode("utf-8"))
        self.assertEqual(req_canon["model"], "deepseek-v4.1-flash:1214")
        self.assertEqual(req_canon.get("think"), "high")
        self.assertEqual(req_legacy["model"], "deepseek-v4.1-flash:1214")
        self.assertEqual(req_legacy.get("think"), "low")

        _files, events = poll_usage_events(env.usage_dir, min_count=2, timeout=5.0, interval=0.02)
        self.assertEqual(len(events), 2)
        self.assertTrue(all(e["provider"] == "ollama" for e in events), events)
        self.assertEqual([e["model"] for e in events], ["deepseek-v4.1-flash:1214", "deepseek-v4.1-flash:1214"])

        stats = poll_stats(proxy_port, min_requests=2, timeout=5.0, interval=0.02)
        self.assertEqual(
            [row["model"] for row in stats.get("by_model", []) if row["provider"] == "ollama"],
            ["deepseek-v4.1-flash:1214"],
        )
