"""OpenRouter provider end-to-end opaque-box CUJs (`--suite cuj`).

Exercises the real compiled `agy-companion` binary (proxy, Sidecar Web UI, and
`doctor`) against hermetic loopback mock OpenRouter and mock CloudCode servers:
1. Dark/dormant unconfigured state (`/_api/get_settings` omits `openrouter` &
   `openrouter_key_status`, `/_api/get_openrouter_key` reports unconfigured
   without creating `openrouter-quota.db`, `doctor --json` passes), S2 guards on
   `/_api/get_openrouter_{models,key}` (`401`/`415`/`405`/`400`), and
   `PROXY_PLACEHOLDER_API_KEY` quarantine on `save_settings`.
2. Configuration via `/_api/save_settings` (`0600` `auth/openrouter.json` inside
   `0700` `auth/`), `/_api/test_connection` (`{"provider": "openrouter"}`),
   zero-restart hot-reload, `GET /v1beta/models`, streaming SSE with keep-alive
   comments + polymorphic `reasoning_details` (`thoughtSignature` base64
   round-trip) + tool call + `role: "tool"` flush order before trailing user
   text + trailing `choices: []` usage/cost chunk, unary `:generateContent`
   preserving canonical `openai/o3-mini-high`, `usage.db` (`v4`) attribution,
   and `0600` `openrouter-quota.db` persistence (`openrouter_call_costs`,
   `openrouter_key_status`, `openrouter_model_prices`).
3. CloudCode `/v1internal:fetchAvailableModels` injection into disjoint
   `M700..=M799` slots (`M719..=M740` for refreshed curated models,
   `companion/or--*`, `gemini-api://or--*`, `(OpenRouter)`) without disturbing
   `M334..=M399` or built-ins, plus non-destructive pause when
   `enabled_models: []`.
4. Tier 3 ZDR enforcement (`zdr_only: true`), zero-restart hot-reload from
   `false -> true -> false` via `/_api/save_settings` (proving no stale client
   reuse), and OpenRouter HTTP `404` ZDR hint when `zdr_only == true`.
5. `POST /_api/get_openrouter_models` Policy 3 coding-fitness tagging
   (`scope: "coding"` vs omitted `"all"`, `coding_ready_count`, `zdr_fetched`,
   `zdr_supported`, `zdr_strict`, `coding_filter_reasons`).
6. Dynamic vision & metadata hydration for non-curated models (e.g.
   `openai/gpt-6.2-sol` with `max_completion_tokens: 944_000`) verifying
   `supportsImages: true`, image MIME types, and compaction-safe
   `maxOutputTokens` caps (`<= 128_000` and `<= maxTokens / 2`).
"""

from __future__ import annotations

import base64
import contextlib
import json
import os
import stat
import time
from pathlib import Path
from typing import Any

from harness import (
    E2ETestCase,
    HttpResponse,
    find_free_port,
    http_raw_request,
    open_usage_db_readonly,
    poll_usage_events,
    run_cli,
    usage_files,
)
from mock_gemini import (
    CapturedRequest,
    JsonAction,
    SseStreamAction,
)

_PLACEHOLDER_KEY = "agy-companion-local"
_EXPECTED_HTTP_REFERER = "https://github.com/Jacksunwei/agy-companion"
_EXPECTED_X_TITLE = "Antigravity Companion"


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


def _build_openrouter_sse_chunk(payload: dict[str, Any]) -> bytes:
    encoded = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return b"data: " + encoded + b"\n\n"


def _sample_openrouter_key_payload() -> dict[str, Any]:
    return {
        "data": {
            "label": "sk-or-v1-e2e",
            "limit": 50.0,
            "limit_remaining": 31.4,
            "limit_reset": "monthly",
            "include_byok_in_limit": True,
            "usage": 18.6,
            "usage_daily": 1.42,
            "usage_weekly": 6.25,
            "usage_monthly": 18.6,
            "byok_usage": 0.85,
            "byok_usage_daily": 0.15,
            "byok_usage_weekly": 0.45,
            "byok_usage_monthly": 0.85,
            "is_free_tier": False,
            "is_provisioning_key": False,
            "rate_limit": {"requests": 200, "interval": "10s"},
        }
    }


def _sample_openrouter_models_payload() -> dict[str, Any]:
    return {
        "data": [
            {
                "id": "anthropic/claude-sonnet-5.5",
                "name": "Anthropic: Claude Sonnet 5.5",
                "context_length": 1000000,
                "top_provider": {"max_completion_tokens": 128000},
                "pricing": {
                    "prompt": "0.000003",
                    "completion": "0.000015",
                    "input_cache_read": "0.0000003",
                    "input_cache_write": "0.00000375",
                    "request": "0",
                    "image": "0",
                },
                "supported_parameters": ["reasoning", "tools", "structured_outputs"],
                "architecture": {
                    "input_modalities": ["text", "image"],
                    "output_modalities": ["text"],
                },
            },
            {
                "id": "openai/o3-mini-high",
                "name": "OpenAI: o3-mini High",
                "context_length": 200000,
                "top_provider": {"max_completion_tokens": 100000},
                "pricing": {
                    "prompt": "0.0000011",
                    "completion": "0.0000044",
                },
                "supported_parameters": ["reasoning", "tools"],
                "architecture": {
                    "input_modalities": ["text"],
                    "output_modalities": ["text"],
                },
            },
        ]
    }


def _assert_svg_data_uri(test: E2ETestCase, uri_val: Any) -> str:
    test.assertIsInstance(uri_val, str)
    assert isinstance(uri_val, str)
    test.assertTrue(uri_val.startswith("data:image/svg+xml;utf8,"), uri_val)
    test.assertFalse(any(ch.isspace() for ch in uri_val), uri_val)
    test.assertFalse(any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in uri_val), uri_val)
    test.assertNotIn("#", uri_val)
    test.assertNotIn("?", uri_val)
    return uri_val


class TestCujOpenRouter(E2ETestCase):
    SUITE = "cuj"
    FEATURE = "OPENROUTER"

    def _wait_sidecar_ready(self, port: int, timeout: float = 5.0) -> None:
        deadline = time.monotonic() + timeout
        last_err = "sidecar not ready"
        while time.monotonic() < deadline:
            try:
                resp = http_raw_request("127.0.0.1", port, "GET", "/", timeout=1.0)
                if resp.status == 200:
                    return
                last_err = f"HTTP {resp.status}"
            except OSError as exc:
                last_err = str(exc)
            time.sleep(0.02)
        self.fail(f"Sidecar Web UI on 127.0.0.1:{port} not ready within {timeout}s: {last_err}")

    def _sidecar_request(
        self,
        port: int,
        method: str,
        endpoint: str,
        *,
        token: str | None = None,
        content_type: str | None = "application/json",
        body: bytes | None = b"{}",
    ) -> HttpResponse:
        headers: dict[str, str] = {}
        if content_type is not None:
            headers["Content-Type"] = content_type
        if token:
            headers["X-Sidecar-Token"] = token
        return http_raw_request(
            "127.0.0.1",
            port,
            method,
            f"/_api/{endpoint}",
            headers=headers,
            body=body if method != "GET" else b"",
            timeout=10.0,
        )

    def _sidecar_post(
        self,
        port: int,
        token: str,
        endpoint: str,
        payload: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        resp = self._sidecar_request(
            port,
            "POST",
            endpoint,
            token=token,
            content_type="application/json",
            body=json.dumps(payload or {}).encode("utf-8"),
        )
        self.assertEqual(
            resp.status,
            200,
            f"/_api/{endpoint} returned HTTP {resp.status}: {resp.text}",
        )
        data = resp.json()
        self.assertIsInstance(data, dict)
        return data

    def _start_serve_with_sidecar(
        self,
        env: Any,
        *,
        cloudcode_upstream_url: str | None = None,
        token: str = "e2e-openrouter-sidecar-token",
    ) -> tuple[Path, int, int, str]:
        proxy_port = find_free_port()
        sidecar_port = find_free_port()
        while sidecar_port == proxy_port:
            sidecar_port = find_free_port()
        cfg = env.write_config(
            env.make_config_dict(
                listen_port=proxy_port,
                cloudcode_upstream_url=cloudcode_upstream_url,
            )
        )
        self.start_proxy(
            env,
            config_path=cfg,
            port=proxy_port,
            extra_env={
                "ANTIGRAVITY_SIDECAR_WEB_PORT": str(sidecar_port),
                "ANTIGRAVITY_SIDECAR_UI_TOKEN": token,
            },
        )
        self._wait_sidecar_ready(sidecar_port)
        return cfg, proxy_port, sidecar_port, token

    def _fetch_catalog(self, proxy_port: int, bearer: str) -> dict[str, Any]:
        resp = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1internal:fetchAvailableModels",
            headers={
                "Content-Type": "application/json",
                "Authorization": f"Bearer {bearer}",
            },
            body=b"{}",
            timeout=10.0,
        )
        self.assertEqual(resp.status, 200, f"fetchAvailableModels failed: {resp.text}")
        data = resp.json()
        self.assertIsInstance(data, dict)
        return data

    def test_cuj_openrouter_dark_dormant_s2_guards_and_placeholder_quarantine(self) -> None:
        """Unconfigured OpenRouter stays dark/dormant, enforces S2 guards on /_api/get_openrouter_*, and quarantines placeholder keys."""
        binary = self.require_binary()
        env = self.make_env()
        cfg, _proxy_port, sidecar_port, token = self._start_serve_with_sidecar(env)
        quota_db = env.usage_dir / "openrouter-quota.db"
        auth_file = env.auth_dir_for_config(cfg) / "openrouter.json"

        # 1. Dark/dormant when unconfigured: get_settings omits openrouter & openrouter_key_status.
        snap = self._sidecar_post(sidecar_port, token, "get_settings")
        self.assertNotIn("openrouter", snap["config"]["providers"])
        self.assertNotIn("openrouter_key_status", snap)
        self.assertFalse(quota_db.exists(), "openrouter-quota.db must not exist when unconfigured")
        self.assertFalse(auth_file.exists(), "auth/openrouter.json must not exist when unconfigured")

        # get_openrouter_key reports unconfigured and still does NOT create openrouter-quota.db.
        key_snap = self._sidecar_post(sidecar_port, token, "get_openrouter_key")
        self.assertIs(key_snap.get("configured"), False, key_snap)
        self.assertIsNone(key_snap.get("key_status"), key_snap)
        self.assertFalse(
            quota_db.exists(),
            "openrouter-quota.db must remain absent after unconfigured get_openrouter_key",
        )

        # doctor --json passes silently with auth_openrouter == "pass".
        doc_res = run_cli(
            [str(binary), "doctor", "--json", "--config", str(cfg)],
            env=env.build_env(),
        )
        self.assertEqual(doc_res.returncode, 0, doc_res.stderr)
        doc = doc_res.json_stdout()
        self.assertIs(doc["ok"], True, doc)
        checks_by_name = {c["name"]: c for c in doc["checks"]}
        self.assertIn("auth_openrouter", checks_by_name, checks_by_name.keys())
        self.assertEqual(checks_by_name["auth_openrouter"]["status"], "pass")

        # 2. S2 security enforcement on both /_api/get_openrouter_models & /_api/get_openrouter_key.
        for endpoint in ("get_openrouter_models", "get_openrouter_key"):
            r_no_tok = self._sidecar_request(sidecar_port, "POST", endpoint, token="")
            self.assertEqual(r_no_tok.status, 401, f"{endpoint} without token: {r_no_tok.text}")

            r_bad_tok = self._sidecar_request(sidecar_port, "POST", endpoint, token="wrong-token")
            self.assertEqual(r_bad_tok.status, 401, f"{endpoint} with wrong token: {r_bad_tok.text}")

            r_bad_ct = self._sidecar_request(
                sidecar_port,
                "POST",
                endpoint,
                token=token,
                content_type="text/plain",
            )
            self.assertEqual(r_bad_ct.status, 415, f"{endpoint} with text/plain: {r_bad_ct.text}")

            r_get = self._sidecar_request(
                sidecar_port,
                "GET",
                endpoint,
                token=token,
                content_type=None,
            )
            self.assertEqual(r_get.status, 405, f"GET {endpoint}: {r_get.text}")

            r_unknown = self._sidecar_request(
                sidecar_port,
                "POST",
                endpoint,
                token=token,
                body=json.dumps({"bogus_unknown_field": 1}).encode("utf-8"),
            )
            self.assertEqual(
                r_unknown.status,
                400,
                f"{endpoint} with unknown JSON field: {r_unknown.text}",
            )

        # 3. Placeholder API key quarantine on save_settings.
        for bad_key in (_PLACEHOLDER_KEY, f"  {_PLACEHOLDER_KEY}  "):
            r_ph = self._sidecar_request(
                sidecar_port,
                "POST",
                "save_settings",
                token=token,
                body=json.dumps(
                    {"providers": {"openrouter": {"api_key": {"set": bad_key}}}}
                ).encode("utf-8"),
            )
            self.assertEqual(
                r_ph.status,
                400,
                f"save_settings must reject placeholder key {bad_key!r}: {r_ph.text}",
            )
        self.assertFalse(
            auth_file.exists(),
            "auth/openrouter.json must not be created for rejected placeholder key",
        )

    def test_cuj_openrouter_hot_reload_streaming_reasoning_tools_unary_and_costs(self) -> None:
        """Hot-reload, streaming SSE (keep-alive, reasoning_details round-trip, tool calls, trailing usage/cost), unary o3-mini-high, usage.db v4, and 0600 openrouter-quota.db."""
        self.require_binary()
        env = self.make_env()
        or_key = "sk-or-v1-e2e-test-key"
        mock_or = self.start_mock_gemini()
        chat_calls: list[CapturedRequest] = []

        def handler(req: CapturedRequest) -> Any:
            if req.path == "/api/v1/key":
                if (
                    req.header("authorization") != f"Bearer {or_key}"
                    or req.header("x-goog-api-key") is not None
                    or "key" in req.query_params
                ):
                    return JsonAction(401, {"error": {"code": 401, "message": "unauthorized"}})
                return JsonAction(200, _sample_openrouter_key_payload())

            if req.path == "/api/v1/models":
                if req.header("x-goog-api-key") is not None or "key" in req.query_params:
                    return JsonAction(401, {"error": {"code": 401, "message": "bad auth"}})
                return JsonAction(200, _sample_openrouter_models_payload())

            if req.path == "/api/v1/chat/completions":
                if (
                    req.header("authorization") != f"Bearer {or_key}"
                    or req.header("x-goog-api-key") is not None
                    or "key" in req.query_params
                ):
                    return JsonAction(401, {"error": {"code": 401, "message": "unauthorized"}})
                chat_calls.append(req)
                payload = json.loads(req.body.decode("utf-8"))

                # Unary call for openai/o3-mini-high
                if payload.get("stream") is False:
                    return JsonAction(
                        200,
                        {
                            "id": "gen-or-e2e-unary",
                            "model": payload["model"],
                            "choices": [
                                {
                                    "index": 0,
                                    "message": {
                                        "role": "assistant",
                                        "content": f"Unary {payload['model']} ok",
                                    },
                                    "finish_reason": "stop",
                                }
                            ],
                            "usage": {
                                "prompt_tokens": 50,
                                "completion_tokens": 10,
                                "total_tokens": 60,
                                "cost": 0.0011,
                                "cost_details": {"upstream_inference_cost": 0.0011},
                            },
                        },
                    )

                # Streaming Turn 1: keep-alive + reasoning_details + text + tool_calls + post-finish usage/cost
                if len(chat_calls) == 1:
                    chunks = [
                        b": OPENROUTER PROCESSING\n\n",
                        _build_openrouter_sse_chunk(
                            {
                                "id": "gen-or-e2e-turn1",
                                "model": "anthropic/claude-sonnet-5.5",
                                "choices": [
                                    {
                                        "index": 0,
                                        "delta": {
                                            "role": "assistant",
                                            "reasoning_details": [
                                                {
                                                    "type": "reasoning.summary",
                                                    "id": "rs_1",
                                                    "index": 0,
                                                    "format": "anthropic-claude-v1",
                                                    "summary": "Checking files...",
                                                },
                                                {
                                                    "type": "reasoning.text",
                                                    "id": "rt_1",
                                                    "index": 1,
                                                    "format": "anthropic-claude-v1",
                                                    "text": "Need to read a.txt",
                                                    "signature": "sig-or-1",
                                                },
                                            ],
                                        },
                                    }
                                ],
                            }
                        ),
                        _build_openrouter_sse_chunk(
                            {
                                "id": "gen-or-e2e-turn1",
                                "model": "anthropic/claude-sonnet-5.5",
                                "choices": [
                                    {
                                        "index": 0,
                                        "delta": {"content": "Let me check that."},
                                    }
                                ],
                            }
                        ),
                        _build_openrouter_sse_chunk(
                            {
                                "id": "gen-or-e2e-turn1",
                                "model": "anthropic/claude-sonnet-5.5",
                                "choices": [
                                    {
                                        "index": 0,
                                        "delta": {
                                            "tool_calls": [
                                                {
                                                    "index": 0,
                                                    "id": "call_or_1",
                                                    "type": "function",
                                                    "function": {
                                                        "name": "read_file",
                                                        "arguments": '{"path":"a.txt"}',
                                                    },
                                                }
                                            ]
                                        },
                                    }
                                ],
                            }
                        ),
                        _build_openrouter_sse_chunk(
                            {
                                "id": "gen-or-e2e-turn1",
                                "model": "anthropic/claude-sonnet-5.5",
                                "choices": [
                                    {
                                        "index": 0,
                                        "delta": {},
                                        "finish_reason": "tool_calls",
                                    }
                                ],
                            }
                        ),
                        _build_openrouter_sse_chunk(
                            {
                                "id": "gen-or-e2e-turn1",
                                "model": "anthropic/claude-sonnet-5.5",
                                "choices": [],
                                "usage": {
                                    "prompt_tokens": 120,
                                    "completion_tokens": 35,
                                    "total_tokens": 155,
                                    "prompt_tokens_details": {
                                        "cached_tokens": 40,
                                        "cache_write_tokens": 10,
                                    },
                                    "completion_tokens_details": {"reasoning_tokens": 12},
                                    "cost": 0.0042,
                                    "cost_details": {"upstream_inference_cost": 0.0042},
                                },
                            }
                        ),
                        b"data: [DONE]\n\n",
                    ]
                    return SseStreamAction(chunks=chunks, status=200)

                # Streaming Turn 2: final answer after tool_response + reasoning_details round-trip
                chunks2 = [
                    _build_openrouter_sse_chunk(
                        {
                            "id": "gen-or-e2e-turn2",
                            "model": "anthropic/claude-sonnet-5.5",
                            "choices": [
                                {
                                    "index": 0,
                                    "delta": {
                                        "role": "assistant",
                                        "content": "File a.txt contains alpha.",
                                    },
                                }
                            ],
                        }
                    ),
                    _build_openrouter_sse_chunk(
                        {
                            "id": "gen-or-e2e-turn2",
                            "model": "anthropic/claude-sonnet-5.5",
                            "choices": [
                                {
                                    "index": 0,
                                    "delta": {},
                                    "finish_reason": "stop",
                                }
                            ],
                        }
                    ),
                    _build_openrouter_sse_chunk(
                        {
                            "id": "gen-or-e2e-turn2",
                            "model": "anthropic/claude-sonnet-5.5",
                            "choices": [],
                            "usage": {
                                "prompt_tokens": 180,
                                "completion_tokens": 15,
                                "total_tokens": 195,
                                "cost": 0.0021,
                                "cost_details": {"upstream_inference_cost": 0.0021},
                            },
                        }
                    ),
                    b"data: [DONE]\n\n",
                ]
                return SseStreamAction(chunks=chunks2, status=200)

            return JsonAction(404, {"error": {"code": 404, "message": f"unexpected {req.path}"}})

        mock_or.set_handler(handler)

        cfg, proxy_port, sidecar_port, token = self._start_serve_with_sidecar(env)
        auth_file = env.auth_dir_for_config(cfg) / "openrouter.json"

        # 1. Configure OpenRouter via /_api/save_settings (no restart!).
        self._sidecar_post(
            sidecar_port,
            token,
            "save_settings",
            {
                "providers": {
                    "openrouter": {
                        "api_key": {"set": or_key},
                        "base_url": f"{mock_or.base_url}/api/v1",
                        "enabled_models": [
                            "anthropic/claude-sonnet-5.5",
                            "openai/o3-mini-high",
                        ],
                    }
                }
            },
        )

        # Verify 0600 auth/openrouter.json in 0700 auth/ and secret redaction.
        self.assertTrue(auth_file.is_file(), "auth/openrouter.json must exist after save_settings")
        self.assertEqual(json.loads(auth_file.read_text(encoding="utf-8"))["api_key"], or_key)
        self.assertNotIn(or_key, cfg.read_text(encoding="utf-8"))
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(auth_file.parent).st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(os.lstat(auth_file).st_mode), 0o600)

        snap = self._sidecar_post(sidecar_port, token, "get_settings")
        self.assertNotIn(or_key, json.dumps(snap))
        or_cfg = snap["config"]["providers"]["openrouter"]
        self.assertIs(or_cfg["api_key_configured"], True)
        self.assertTrue(or_cfg.get("api_key_hint"))

        # 2. test_connection succeeds against mock GET /api/v1/key without leaking key.
        tc = self._sidecar_post(sidecar_port, token, "test_connection", {"provider": "openrouter"})
        self.assertIs(tc.get("ok"), True, f"test_connection failed: {tc}")
        self.assertNotIn(or_key, json.dumps(tc))

        # 3. Hot-reload activates OpenRouter on the live proxy without restart.
        env.bump_mtime(cfg, delta=3.0)
        env.bump_mtime(auth_file, delta=3.0)

        v1_models_resp = http_raw_request("127.0.0.1", proxy_port, "GET", "/v1beta/models")
        self.assertEqual(v1_models_resp.status, 200, v1_models_resp.text)
        v1_names = {
            m["name"]
            for m in v1_models_resp.json().get("models", [])
            if isinstance(m, dict) and isinstance(m.get("name"), str)
        }
        self.assertIn("models/or--anthropic~sclaude-sonnet-5.5", v1_names)
        self.assertIn("models/or--openai~so3-mini-high", v1_names)

        # 4. Streaming SSE Turn 1 (with dummy x-goog-api-key that OpenRouter MUST ignore).
        r1 = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/or--anthropic~sclaude-sonnet-5.5~ehigh:streamGenerateContent?alt=sse",
            headers={
                "Content-Type": "application/json",
                "x-goog-api-key": "AIzaDummyIgnored01",
            },
            body=json.dumps(
                {
                    "contents": [{"role": "user", "parts": [{"text": "Inspect a.txt"}]}],
                    "tools": [
                        {
                            "functionDeclarations": [
                                {
                                    "name": "read_file",
                                    "parameters": {
                                        "type": "OBJECT",
                                        "properties": {"path": {"type": "STRING"}},
                                        "required": ["path"],
                                    },
                                }
                            ]
                        }
                    ],
                }
            ).encode("utf-8"),
        )
        self.assertEqual(r1.status, 200, r1.text)
        frames1 = _parse_sse_json_frames(r1.text)
        self.assertTrue(frames1, f"Expected Gemini SSE frames, got: {r1.text}")

        # Verify outbound Turn 1 headers & body sent to mock OpenRouter.
        self.assertEqual(len(chat_calls), 1)
        call1 = chat_calls[0]
        self.assertEqual(call1.header("authorization"), f"Bearer {or_key}")
        self.assertIsNone(call1.header("x-goog-api-key"))
        self.assertEqual(call1.header("http-referer"), _EXPECTED_HTTP_REFERER)
        self.assertEqual(call1.header("x-title"), _EXPECTED_X_TITLE)
        body1 = json.loads(call1.body.decode("utf-8"))
        self.assertEqual(body1["model"], "anthropic/claude-sonnet-5.5")
        self.assertIs(body1["stream"], True)
        self.assertEqual(body1.get("stream_options"), {"include_usage": True})
        self.assertEqual(body1.get("usage"), {"include": True})
        self.assertEqual(body1.get("reasoning", {}).get("effort"), "high")

        # Verify Gemini SSE response parts: thought, valid base64 thoughtSignature, functionCall, finishReason, usageMetadata, responseId.
        all_parts1 = [
            p
            for frame in frames1
            for cand in frame.get("candidates", [])
            for p in cand.get("content", {}).get("parts", [])
        ]
        self.assertTrue(
            any(p.get("thought") is True for p in all_parts1),
            f"Expected thought:true part in {all_parts1}",
        )
        sig_parts = [p["thoughtSignature"] for p in all_parts1 if isinstance(p.get("thoughtSignature"), str)]
        self.assertTrue(sig_parts, f"Expected thoughtSignature in {all_parts1}")
        thought_sig = sig_parts[0]
        decoded_sig = base64.b64decode(thought_sig.encode("ascii"), validate=True).decode("utf-8")
        self.assertTrue(
            decoded_sig.startswith("agyc:chat:v1:"),
            f"Unexpected thoughtSignature prefix: {decoded_sig}",
        )

        fc_parts = [p["functionCall"] for p in all_parts1 if "functionCall" in p]
        self.assertEqual(len(fc_parts), 1, f"Expected 1 functionCall part: {fc_parts}")
        self.assertEqual(fc_parts[0]["name"], "read_file")
        self.assertEqual(fc_parts[0]["args"], {"path": "a.txt"})
        self.assertEqual(fc_parts[0]["id"], "call_or_1")

        finish_reasons = [
            cand["finishReason"]
            for frame in frames1
            for cand in frame.get("candidates", [])
            if "finishReason" in cand
        ]
        self.assertIn("STOP", finish_reasons)

        usage_frames = [f["usageMetadata"] for f in frames1 if "usageMetadata" in f]
        self.assertTrue(usage_frames, f"Expected usageMetadata in {frames1}")
        last_usage = usage_frames[-1]
        self.assertEqual(last_usage["promptTokenCount"], 120)
        # Mock upstream completion_tokens=35 includes reasoning_tokens=12, so candidatesTokenCount==23.
        self.assertEqual(last_usage["candidatesTokenCount"], 23)
        self.assertEqual(last_usage["cachedContentTokenCount"], 40)
        self.assertEqual(last_usage["thoughtsTokenCount"], 12)
        self.assertTrue(
            all(f.get("responseId") == "gen-or-e2e-turn1" for f in frames1 if "responseId" in f),
            frames1,
        )
        self.assertTrue(any(f.get("responseId") == "gen-or-e2e-turn1" for f in frames1))

        # 5. Follow-up Turn 2 echoing thoughtSignature + functionResponse + mixed trailing user text.
        r2 = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/or--anthropic~sclaude-sonnet-5.5~ehigh:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {
                    "contents": [
                        {"role": "user", "parts": [{"text": "Inspect a.txt"}]},
                        {
                            "role": "model",
                            "parts": [
                                {
                                    "thought": True,
                                    "text": "Checking files...",
                                    "thoughtSignature": thought_sig,
                                },
                                {"text": "Let me check that."},
                                {
                                    "functionCall": {
                                        "id": "call_or_1",
                                        "name": "read_file",
                                        "args": {"path": "a.txt"},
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
                                        "id": "call_or_1",
                                        "name": "read_file",
                                        "response": {"content": "alpha"},
                                    }
                                },
                                {"text": "Summarize the file"},
                            ],
                        },
                    ]
                }
            ).encode("utf-8"),
        )
        self.assertEqual(r2.status, 200, r2.text)
        self.assertIn("File a.txt contains alpha.", r2.text)

        self.assertEqual(len(chat_calls), 2)
        body2 = json.loads(chat_calls[1].body.decode("utf-8"))
        msgs2 = body2["messages"]
        self.assertEqual(
            [m["role"] for m in msgs2],
            ["user", "assistant", "tool", "user"],
            f"role:tool must be flushed before trailing role:user text: {msgs2}",
        )
        assistant_msg = msgs2[1]
        self.assertIsInstance(assistant_msg.get("reasoning_details"), list)
        rd_serialized = json.dumps(assistant_msg["reasoning_details"])
        self.assertIn("sig-or-1", rd_serialized)
        self.assertIn("Checking files...", rd_serialized)
        self.assertEqual(msgs2[2]["tool_call_id"], "call_or_1")
        self.assertIn("Preface context", msgs2[3]["content"])
        self.assertIn("Summarize the file", msgs2[3]["content"])

        # 6. Unary :generateContent to openai/o3-mini-high preserves canonical '-high' suffix!
        r3 = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/or--openai~so3-mini-high:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {"contents": [{"role": "user", "parts": [{"text": "Unary hello"}]}]}
            ).encode("utf-8"),
        )
        self.assertEqual(r3.status, 200, r3.text)
        r3_json = r3.json()
        self.assertEqual(r3_json["responseId"], "gen-or-e2e-unary")
        self.assertEqual(
            r3_json["candidates"][0]["content"]["parts"][0]["text"],
            "Unary openai/o3-mini-high ok",
        )
        self.assertEqual(len(chat_calls), 3)
        body3 = json.loads(chat_calls[2].body.decode("utf-8"))
        self.assertIs(body3["stream"], False)
        self.assertEqual(
            body3["model"],
            "openai/o3-mini-high",
            "Canonical openai/o3-mini-high must not be stripped to openai/o3-mini",
        )

        # 7. Sidecar /_api/get_openrouter_key & /_api/get_openrouter_models populate quota DB.
        key_res = self._sidecar_post(sidecar_port, token, "get_openrouter_key")
        self.assertIs(key_res.get("configured"), True, key_res)
        self.assertIsInstance(key_res.get("key_status"), dict, key_res)

        models_res = self._sidecar_post(sidecar_port, token, "get_openrouter_models")
        listed_models = models_res.get("models", [])
        listed_ids = {m.get("id") for m in listed_models if isinstance(m, dict)}
        self.assertIn("anthropic/claude-sonnet-5.5", listed_ids)
        self.assertIn("openai/o3-mini-high", listed_ids)

        # 8. Verify usage.db (PRAGMA user_version == 4) recorded canonical OpenRouter rows.
        _files, events = poll_usage_events(env.usage_dir, min_count=3, timeout=5.0, interval=0.02)
        self.assertEqual(len(events), 3, events)
        self.assertTrue(all(e["provider"] == "openrouter" for e in events), events)
        self.assertTrue(all(e["source"] == "proxy" for e in events), events)
        self.assertEqual(
            [e["model"] for e in events],
            [
                "anthropic/claude-sonnet-5.5",
                "anthropic/claude-sonnet-5.5",
                "openai/o3-mini-high",
            ],
        )
        dbs = usage_files(env.usage_dir)
        self.assertTrue(dbs, "usage.db must exist")
        with contextlib.closing(open_usage_db_readonly(dbs[0])) as conn:
            user_ver = conn.execute("PRAGMA user_version").fetchone()[0]
        self.assertEqual(user_ver, 4, "usage.db PRAGMA user_version must remain 4")

        # 9. Verify sibling 0600 openrouter-quota.db persisted call costs, key status & model prices.
        quota_db = env.usage_dir / "openrouter-quota.db"
        deadline = time.monotonic() + 5.0
        cost_rows: dict[str, tuple[str, float | None, float | None, int]] = {}
        key_row: Any = None
        price_rows: dict[str, tuple[float | None, float | None]] = {}
        while time.monotonic() < deadline:
            if quota_db.is_file():
                try:
                    with contextlib.closing(open_usage_db_readonly(quota_db)) as conn:
                        cost_rows = {
                            r[0]: (r[1], r[2], r[3], r[4])
                            for r in conn.execute(
                                "SELECT response_id, model, cost_usd, upstream_inference_cost_usd, is_byok "
                                "FROM openrouter_call_costs"
                            ).fetchall()
                        }
                        key_row = conn.execute(
                            "SELECT limit_usd, limit_remaining_usd, usage_daily_usd, usage_monthly_usd "
                            "FROM openrouter_key_status WHERE id = 1"
                        ).fetchone()
                        price_rows = {
                            r[0]: (r[1], r[2])
                            for r in conn.execute(
                                "SELECT model_id, prompt_usd_per_token, completion_usd_per_token "
                                "FROM openrouter_model_prices"
                            ).fetchall()
                        }
                    if (
                        "gen-or-e2e-turn1" in cost_rows
                        and "gen-or-e2e-unary" in cost_rows
                        and key_row is not None
                        and "anthropic/claude-sonnet-5.5" in price_rows
                        and "openai/o3-mini-high" in price_rows
                    ):
                        break
                except Exception:
                    pass
            time.sleep(0.02)

        self.assertTrue(quota_db.is_file(), "openrouter-quota.db must exist")
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(quota_db).st_mode), 0o600)

        self.assertIn("gen-or-e2e-turn1", cost_rows, cost_rows)
        self.assertEqual(cost_rows["gen-or-e2e-turn1"][0], "anthropic/claude-sonnet-5.5")
        self.assertAlmostEqual(float(cost_rows["gen-or-e2e-turn1"][1] or 0.0), 0.0042, places=7)
        self.assertIn("gen-or-e2e-unary", cost_rows, cost_rows)
        self.assertEqual(cost_rows["gen-or-e2e-unary"][0], "openai/o3-mini-high")
        self.assertAlmostEqual(float(cost_rows["gen-or-e2e-unary"][1] or 0.0), 0.0011, places=7)

        self.assertIsNotNone(key_row, "openrouter_key_status row must be persisted")
        assert key_row is not None
        self.assertAlmostEqual(float(key_row[0]), 50.0, places=5)
        self.assertAlmostEqual(float(key_row[1]), 31.4, places=5)
        self.assertAlmostEqual(float(key_row[2]), 1.42, places=5)
        self.assertAlmostEqual(float(key_row[3]), 18.6, places=5)

        self.assertIn("anthropic/claude-sonnet-5.5", price_rows, price_rows)
        self.assertAlmostEqual(float(price_rows["anthropic/claude-sonnet-5.5"][0] or 0.0), 0.000003, places=9)
        self.assertAlmostEqual(float(price_rows["anthropic/claude-sonnet-5.5"][1] or 0.0), 0.000015, places=9)
        self.assertIn("openai/o3-mini-high", price_rows, price_rows)

    def test_cuj_openrouter_cloudcode_m700_slots_and_pause_semantics(self) -> None:
        """CloudCode fetchAvailableModels injects M700..=M799 OpenRouter slots when authenticated and injects zero when paused via enabled_models: []."""
        self.require_binary()
        env = self.make_env()
        or_key = "sk-or-v1-e2e-cc-key"

        mock = self.start_mock_gemini()

        def handler(req: CapturedRequest) -> Any:
            if ":fetchAvailableModels" in req.path:
                return JsonAction(200, _sample_catalog())
            if req.path == "/api/v1/key":
                return JsonAction(200, _sample_openrouter_key_payload())
            if req.path == "/api/v1/models":
                return JsonAction(200, _sample_openrouter_models_payload())
            return JsonAction(404, {"error": f"unexpected path {req.path}"})

        mock.set_handler(handler)

        cfg, proxy_port, sidecar_port, token = self._start_serve_with_sidecar(
            env,
            cloudcode_upstream_url=mock.base_url,
        )
        auth_file = env.auth_dir_for_config(cfg) / "openrouter.json"

        # 1. Day-0 unconfigured catalog injects zero OpenRouter models or M700..=M799 slots.
        cat0 = self._fetch_catalog(proxy_port, "or-day0")
        models0 = cat0.get("models", {})
        self.assertFalse(any(k.startswith("companion/or--") for k in models0), models0.keys())
        m700_band = {f"MODEL_PLACEHOLDER_M{i}" for i in range(700, 800)}
        self.assertFalse(
            any(v.get("model") in m700_band for v in models0.values() if isinstance(v, dict)),
            "M700..=M799 must be empty while OpenRouter is unconfigured",
        )

        # 2. Configure OpenRouter with curated + dynamic models and hot-reload.
        self._sidecar_post(
            sidecar_port,
            token,
            "save_settings",
            {
                "providers": {
                    "openrouter": {
                        "api_key": {"set": or_key},
                        "base_url": f"{mock.base_url}/api/v1",
                        "enabled_models": [
                            "anthropic/claude-sonnet-5.5",
                            "openai/o3-mini-high",
                        ],
                    }
                }
            },
        )
        env.bump_mtime(cfg, delta=3.0)
        env.bump_mtime(auth_file, delta=3.0)

        cat1 = self._fetch_catalog(proxy_port, "or-day1")
        models1 = cat1.get("models", {})
        self.assertEqual(models1["gemini-4-carbon-high"]["model"], "MODEL_PLACEHOLDER_M427")

        or_entries = {k: v for k, v in models1.items() if k.startswith("companion/or--")}
        self.assertTrue(or_entries, f"Expected companion/or-- models in {sorted(models1.keys())}")
        self.assertIn("companion/or--anthropic~sclaude-sonnet-5.5-high", or_entries)
        self.assertIn("companion/or--openai~so3-mini-high", or_entries)

        seen_slots: set[str] = set()
        for key, entry in or_entries.items():
            slot = entry.get("model")
            self.assertIsInstance(slot, str, f"Missing slot for {key}: {entry}")
            assert isinstance(slot, str)
            self.assertTrue(slot.startswith("MODEL_PLACEHOLDER_M"), f"Bad slot {slot} for {key}")
            slot_num = int(slot.removeprefix("MODEL_PLACEHOLDER_M"))
            self.assertGreaterEqual(slot_num, 700, f"Slot {slot} for {key} outside M700..=M799")
            self.assertLessEqual(slot_num, 799, f"Slot {slot} for {key} outside M700..=M799")
            if key.startswith("companion/or--anthropic~sclaude-sonnet-5.5-"):
                self.assertGreaterEqual(slot_num, 719, f"Curated slot {slot} for {key} must be in M719..=M740")
                self.assertLessEqual(slot_num, 740, f"Curated slot {slot} for {key} must be in M719..=M740")
            self.assertNotIn(slot, seen_slots, f"Duplicate slot {slot} for {key}")
            seen_slots.add(slot)

            model_url = entry.get("modelUrl")
            self.assertIsInstance(model_url, str, f"Missing modelUrl for {key}: {entry}")
            assert isinstance(model_url, str)
            self.assertTrue(
                model_url.startswith("gemini-api://or--"),
                f"Expected gemini-api://or-- modelUrl for {key}, got {model_url!r}",
            )
            self.assertIn("(OpenRouter)", entry.get("displayName", ""), entry)

            icon = entry.get("iconDetails")
            self.assertIsInstance(icon, dict, f"Missing iconDetails for {key}")
            assert isinstance(icon, dict)
            _assert_svg_data_uri(self, icon.get("uri"))

        # Verify effort-variant URL uses ~e<effort> while groupedModels uses companion/<base_slug>.
        self.assertEqual(
            or_entries["companion/or--anthropic~sclaude-sonnet-5.5-high"]["modelUrl"],
            "gemini-api://or--anthropic~sclaude-sonnet-5.5~ehigh",
        )
        self.assertEqual(
            or_entries["companion/or--openai~so3-mini-high"]["modelUrl"],
            "gemini-api://or--openai~so3-mini-high",
        )
        grouped1 = cat1.get("groupedModels", {})
        self.assertIn("companion/or--anthropic~sclaude-sonnet-5.5", grouped1)

        # 3. Non-destructive pause: enabled_models: [] injects ZERO OpenRouter models while keeping auth/openrouter.json.
        self._sidecar_post(
            sidecar_port,
            token,
            "save_settings",
            {"providers": {"openrouter": {"enabled_models": []}}},
        )
        env.bump_mtime(cfg, delta=6.0)
        self.assertTrue(auth_file.is_file(), "enabled_models: [] pause must keep auth/openrouter.json")

        cat_paused = self._fetch_catalog(proxy_port, "or-paused")
        models_paused = cat_paused.get("models", {})
        self.assertFalse(
            any(k.startswith("companion/or--") for k in models_paused),
            f"Paused OpenRouter must inject zero models: {sorted(models_paused.keys())}",
        )
        self.assertFalse(
            any(v.get("model") in m700_band for v in models_paused.values() if isinstance(v, dict)),
            "Paused OpenRouter must claim zero M700..=M799 slots",
        )

        v1_paused = http_raw_request("127.0.0.1", proxy_port, "GET", "/v1beta/models")
        self.assertEqual(v1_paused.status, 200, v1_paused.text)
        paused_names = {
            m["name"]
            for m in v1_paused.json().get("models", [])
            if isinstance(m, dict) and isinstance(m.get("name"), str)
        }
        self.assertFalse(
            any(name.startswith("models/or--") for name in paused_names),
            f"Paused OpenRouter must not list models in /v1beta/models: {sorted(paused_names)}",
        )

    def test_cuj_openrouter_zdr_enforcement_hot_reload_and_404_hint(self) -> None:
        """Tier 3 ZDR hot-reloads false -> true -> false without restart, injects provider.zdr/data_collection, and appends ZDR hint on HTTP 404."""
        self.require_binary()
        env = self.make_env()
        or_key = "sk-or-v1-e2e-zdr-key"
        mock_or = self.start_mock_gemini()
        chat_bodies: list[dict[str, Any]] = []
        state_flags = {"return_404": False}

        def handler(req: CapturedRequest) -> Any:
            if req.path == "/api/v1/key":
                return JsonAction(200, _sample_openrouter_key_payload())
            if req.path == "/api/v1/models":
                return JsonAction(200, _sample_openrouter_models_payload())
            if req.path == "/api/v1/chat/completions":
                if req.header("authorization") != f"Bearer {or_key}":
                    return JsonAction(401, {"error": {"code": 401, "message": "unauthorized"}})
                payload = json.loads(req.body.decode("utf-8"))
                chat_bodies.append(payload)
                if state_flags["return_404"]:
                    return JsonAction(
                        404,
                        {
                            "error": {
                                "code": 404,
                                "message": "No endpoints found matching your data policy",
                            }
                        },
                    )
                return JsonAction(
                    200,
                    {
                        "id": f"gen-or-zdr-{len(chat_bodies)}",
                        "model": payload["model"],
                        "choices": [
                            {
                                "index": 0,
                                "message": {"role": "assistant", "content": "zdr-ok"},
                                "finish_reason": "stop",
                            }
                        ],
                        "usage": {
                            "prompt_tokens": 12,
                            "completion_tokens": 4,
                            "total_tokens": 16,
                        },
                    },
                )
            return JsonAction(404, {"error": {"code": 404, "message": f"unexpected {req.path}"}})

        mock_or.set_handler(handler)

        cfg, proxy_port, sidecar_port, token = self._start_serve_with_sidecar(env)
        auth_file = env.auth_dir_for_config(cfg) / "openrouter.json"

        # 1. Configure OpenRouter with zdr_only=False (default) and verify no provider block is sent.
        self._sidecar_post(
            sidecar_port,
            token,
            "save_settings",
            {
                "providers": {
                    "openrouter": {
                        "api_key": {"set": or_key},
                        "base_url": f"{mock_or.base_url}/api/v1",
                        "enabled_models": ["anthropic/claude-sonnet-5.5"],
                        "zdr_only": False,
                    }
                }
            },
        )
        env.bump_mtime(cfg, delta=3.0)
        env.bump_mtime(auth_file, delta=3.0)

        snap_off = self._sidecar_post(sidecar_port, token, "get_settings")
        self.assertFalse(bool(snap_off["config"]["providers"]["openrouter"].get("zdr_only", False)))

        r_off = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/or--anthropic~sclaude-sonnet-5.5:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {"contents": [{"role": "user", "parts": [{"text": "standard call"}]}]}
            ).encode("utf-8"),
        )
        self.assertEqual(r_off.status, 200, r_off.text)
        self.assertEqual(len(chat_bodies), 1)
        self.assertNotIn("provider", chat_bodies[0], f"zdr_only=false must not inject provider: {chat_bodies[0]}")

        # 2. Hot-reload zdr_only: false -> true via /_api/save_settings WITHOUT restarting proxy.
        self._sidecar_post(
            sidecar_port,
            token,
            "save_settings",
            {"providers": {"openrouter": {"zdr_only": True}}},
        )
        env.bump_mtime(cfg, delta=6.0)

        snap_on = self._sidecar_post(sidecar_port, token, "get_settings")
        self.assertIs(snap_on["config"]["providers"]["openrouter"].get("zdr_only"), True)

        r_on = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/or--anthropic~sclaude-sonnet-5.5:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {"contents": [{"role": "user", "parts": [{"text": "zdr enforced call"}]}]}
            ).encode("utf-8"),
        )
        self.assertEqual(r_on.status, 200, r_on.text)
        self.assertEqual(len(chat_bodies), 2)
        self.assertEqual(
            chat_bodies[1].get("provider"),
            {"zdr": True, "data_collection": "deny"},
            f"Hot-reloaded zdr_only=true must immediately inject provider policy: {chat_bodies[1]}",
        )

        # 3. HTTP 404 from OpenRouter while zdr_only=true includes actionable ZDR hint.
        state_flags["return_404"] = True
        r_404_zdr = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/or--anthropic~sclaude-sonnet-5.5:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {"contents": [{"role": "user", "parts": [{"text": "no zdr endpoint"}]}]}
            ).encode("utf-8"),
        )
        self.assertEqual(r_404_zdr.status, 404, r_404_zdr.text)
        err_msg_on = str(r_404_zdr.json().get("error", {}).get("message", ""))
        self.assertIn(
            "Zero Data Retention is enabled",
            err_msg_on,
            f"Expected actionable ZDR hint on HTTP 404 with zdr_only=true, got: {r_404_zdr.text}",
        )

        # 4. Hot-reload zdr_only back to false: stops injecting provider and omits ZDR hint on 404.
        self._sidecar_post(
            sidecar_port,
            token,
            "save_settings",
            {"providers": {"openrouter": {"zdr_only": False}}},
        )
        env.bump_mtime(cfg, delta=9.0)

        r_404_std = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/or--anthropic~sclaude-sonnet-5.5:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {"contents": [{"role": "user", "parts": [{"text": "standard 404"}]}]}
            ).encode("utf-8"),
        )
        self.assertEqual(r_404_std.status, 404, r_404_std.text)
        self.assertEqual(len(chat_bodies), 4)
        self.assertNotIn("provider", chat_bodies[3], f"zdr_only=false must clear provider policy: {chat_bodies[3]}")
        err_msg_off = str(r_404_std.json().get("error", {}).get("message", ""))
        self.assertNotIn(
            "Zero Data Retention is enabled",
            err_msg_off,
            f"Standard 404 must not include ZDR hint when zdr_only=false: {r_404_std.text}",
        )

    def test_cuj_openrouter_catalog_scope_coding_and_zdr_metadata(self) -> None:
        """POST /_api/get_openrouter_models supports scope='coding' vs default 'all', coding_ready_count, /endpoints/zdr join, and coding_filter_reasons."""
        self.require_binary()
        env = self.make_env()
        or_key = "sk-or-v1-e2e-catalog-key"
        mock_or = self.start_mock_gemini()

        catalog_payload = {
            "data": [
                {
                    "id": "anthropic/claude-sonnet-5.5",
                    "name": "Anthropic: Claude Sonnet 5.5",
                    "context_length": 1000000,
                    "top_provider": {"max_completion_tokens": 128000},
                    "pricing": {"prompt": "0.000003", "completion": "0.000015"},
                    "supported_parameters": ["reasoning", "tools", "structured_outputs"],
                    "architecture": {
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["text"],
                    },
                },
                {
                    "id": "deepseek/deepseek-v4.1-flash",
                    "name": "DeepSeek: V4.1 Flash",
                    "context_length": 1048576,
                    "top_provider": {"max_completion_tokens": 65536},
                    "pricing": {"prompt": "0.0000004", "completion": "0.0000016"},
                    "supported_parameters": ["reasoning", "tools"],
                    "architecture": {
                        "input_modalities": ["text"],
                        "output_modalities": ["text"],
                    },
                },
                {
                    "id": "qwen/qwen4-coder:free",
                    "name": "Qwen: Qwen4 Coder (free)",
                    "context_length": 131072,
                    "top_provider": {"max_completion_tokens": 32768},
                    "pricing": {"prompt": "0", "completion": "0"},
                    "supported_parameters": ["tools"],
                    "architecture": {
                        "input_modalities": ["text"],
                        "output_modalities": ["text"],
                    },
                },
                {
                    "id": "anthropic/claude-mythos-5",
                    "name": "Anthropic: Claude Mythos 5",
                    "context_length": 1000000,
                    "top_provider": {"max_completion_tokens": 64000},
                    "pricing": {"prompt": "0.000004", "completion": "0.00002"},
                    "supported_parameters": ["reasoning", "tools"],
                    "architecture": {
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["text"],
                    },
                },
                {
                    "id": "openrouter/auto",
                    "name": "Auto Router",
                    "context_length": 200000,
                    "pricing": {"prompt": "-1", "completion": "-1"},
                    "supported_parameters": [],
                    "architecture": {
                        "input_modalities": ["text"],
                        "output_modalities": ["text"],
                    },
                },
                {
                    "id": "black-forest-labs/flux-2-pro",
                    "name": "Black Forest Labs: FLUX.2 Pro",
                    "context_length": 4096,
                    "pricing": {"prompt": "0", "completion": "0", "image": "0.04"},
                    "supported_parameters": [],
                    "architecture": {
                        "input_modalities": ["text"],
                        "output_modalities": ["image"],
                    },
                },
            ]
        }
        zdr_payload = {
            "data": [
                {
                    "model_id": "anthropic/claude-sonnet-5.5",
                    "status": 0,
                    "safety_retention": False,
                },
                {
                    "model_id": "deepseek/deepseek-v4.1-flash",
                    "status": 0,
                    "safety_retention": True,
                },
                {
                    "model_id": "qwen/qwen4-coder:free",
                    "status": -2,
                    "safety_retention": False,
                },
            ]
        }

        def handler(req: CapturedRequest) -> Any:
            if req.path == "/api/v1/key":
                return JsonAction(200, _sample_openrouter_key_payload())
            if req.path == "/api/v1/models":
                return JsonAction(200, catalog_payload)
            if req.path == "/api/v1/endpoints/zdr":
                return JsonAction(200, zdr_payload)
            return JsonAction(404, {"error": {"code": 404, "message": f"unexpected {req.path}"}})

        mock_or.set_handler(handler)

        cfg, _proxy_port, sidecar_port, token = self._start_serve_with_sidecar(env)
        auth_file = env.auth_dir_for_config(cfg) / "openrouter.json"

        self._sidecar_post(
            sidecar_port,
            token,
            "save_settings",
            {
                "providers": {
                    "openrouter": {
                        "api_key": {"set": or_key},
                        "base_url": f"{mock_or.base_url}/api/v1",
                    }
                }
            },
        )
        env.bump_mtime(cfg, delta=3.0)
        env.bump_mtime(auth_file, delta=3.0)

        # 1. Default omitted scope returns ALL 6 models with Policy 3 & ZDR annotations.
        res_all = self._sidecar_post(sidecar_port, token, "get_openrouter_models", {})
        self.assertEqual(res_all.get("total_count"), 6, res_all)
        self.assertEqual(res_all.get("coding_ready_count"), 4, res_all)
        self.assertIs(res_all.get("zdr_fetched"), True, res_all)
        self.assertIsNone(res_all.get("zdr_error"), res_all)
        by_id_all = {m["id"]: m for m in res_all.get("models", [])}
        self.assertEqual(len(by_id_all), 6, sorted(by_id_all.keys()))

        self.assertIs(by_id_all["anthropic/claude-sonnet-5.5"]["coding_ready"], True)
        self.assertIs(by_id_all["anthropic/claude-sonnet-5.5"]["zdr_supported"], True)
        self.assertIs(by_id_all["anthropic/claude-sonnet-5.5"]["zdr_strict"], True)

        self.assertIs(by_id_all["deepseek/deepseek-v4.1-flash"]["coding_ready"], True)
        self.assertIs(by_id_all["deepseek/deepseek-v4.1-flash"]["zdr_supported"], True)
        self.assertIs(by_id_all["deepseek/deepseek-v4.1-flash"]["zdr_strict"], False)

        # Degraded status=-2 ZDR endpoint must be ignored.
        self.assertIs(by_id_all["qwen/qwen4-coder:free"]["coding_ready"], True)
        self.assertIs(by_id_all["qwen/qwen4-coder:free"]["zdr_supported"], False)
        self.assertIs(by_id_all["qwen/qwen4-coder:free"]["zdr_strict"], False)

        # Mythos must not trigger G8 non_coding_specialty false positive.
        self.assertIs(by_id_all["anthropic/claude-mythos-5"]["coding_ready"], True)

        auto_m = by_id_all["openrouter/auto"]
        self.assertIs(auto_m["coding_ready"], False)
        self.assertIn("no_tools", auto_m.get("coding_filter_reasons", []))
        self.assertIn("dynamic_router", auto_m.get("coding_filter_reasons", []))

        flux_m = by_id_all["black-forest-labs/flux-2-pro"]
        self.assertIs(flux_m["coding_ready"], False)
        self.assertIn("non_text_output", flux_m.get("coding_filter_reasons", []))
        self.assertIn("no_tools", flux_m.get("coding_filter_reasons", []))
        self.assertIn("low_context", flux_m.get("coding_filter_reasons", []))

        # 2. scope="coding" filters list to coding_ready models while preserving total_count & coding_ready_count.
        res_coding = self._sidecar_post(
            sidecar_port,
            token,
            "get_openrouter_models",
            {"scope": "coding"},
        )
        self.assertEqual(res_coding.get("total_count"), 6, res_coding)
        self.assertEqual(res_coding.get("coding_ready_count"), 4, res_coding)
        self.assertIs(res_coding.get("zdr_fetched"), True, res_coding)
        coding_ids = {m["id"] for m in res_coding.get("models", [])}
        self.assertEqual(
            coding_ids,
            {
                "anthropic/claude-sonnet-5.5",
                "deepseek/deepseek-v4.1-flash",
                "qwen/qwen4-coder:free",
                "anthropic/claude-mythos-5",
            },
        )
        self.assertTrue(all(m.get("coding_ready") is True for m in res_coding["models"]))

        # 3. scope="coding" + free_only=true returns only the coding-ready free model.
        res_free = self._sidecar_post(
            sidecar_port,
            token,
            "get_openrouter_models",
            {"scope": "coding", "free_only": True},
        )
        self.assertEqual([m["id"] for m in res_free.get("models", [])], ["qwen/qwen4-coder:free"])

    def test_cuj_openrouter_dynamic_vision_and_output_cap_hydration(self) -> None:
        """Dynamic non-curated OpenRouter models hydrate supportsImages, MIME types, and capped maxOutputTokens from /_api/get_openrouter_models."""
        self.require_binary()
        env = self.make_env()
        or_key = "sk-or-v1-e2e-vision-key"
        mock = self.start_mock_gemini()

        models_payload = {
            "data": [
                {
                    "id": "openai/gpt-6.2-sol",
                    "name": "OpenAI: GPT-6.2 Sol",
                    "context_length": 1000000,
                    "top_provider": {"max_completion_tokens": 944000},
                    "pricing": {"prompt": "0.000002", "completion": "0.00001"},
                    "supported_parameters": ["reasoning", "tools"],
                    "architecture": {
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["text"],
                    },
                },
                {
                    "id": "acme/compact-vision",
                    "name": "Acme: Compact Vision",
                    "context_length": 131072,
                    "top_provider": {"max_completion_tokens": 128000},
                    "pricing": {"prompt": "0.000001", "completion": "0.000004"},
                    "supported_parameters": ["tools"],
                    "architecture": {
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["text"],
                    },
                },
                {
                    "id": "acme/text-only-coder",
                    "name": "Acme: Text Only Coder",
                    "context_length": 200000,
                    "top_provider": {"max_completion_tokens": 32768},
                    "pricing": {"prompt": "0.000001", "completion": "0.000003"},
                    "supported_parameters": ["tools"],
                    "architecture": {
                        "input_modalities": ["text"],
                        "output_modalities": ["text"],
                    },
                },
            ]
        }
        zdr_payload = {
            "data": [
                {
                    "model_id": "openai/gpt-6.2-sol",
                    "status": 0,
                    "safety_retention": False,
                }
            ]
        }

        def handler(req: CapturedRequest) -> Any:
            if ":fetchAvailableModels" in req.path:
                return JsonAction(200, _sample_catalog())
            if req.path == "/api/v1/key":
                return JsonAction(200, _sample_openrouter_key_payload())
            if req.path == "/api/v1/models":
                return JsonAction(200, models_payload)
            if req.path == "/api/v1/endpoints/zdr":
                return JsonAction(200, zdr_payload)
            return JsonAction(404, {"error": f"unexpected path {req.path}"})

        mock.set_handler(handler)

        cfg, proxy_port, sidecar_port, token = self._start_serve_with_sidecar(
            env,
            cloudcode_upstream_url=mock.base_url,
        )
        auth_file = env.auth_dir_for_config(cfg) / "openrouter.json"

        self._sidecar_post(
            sidecar_port,
            token,
            "save_settings",
            {
                "providers": {
                    "openrouter": {
                        "api_key": {"set": or_key},
                        "base_url": f"{mock.base_url}/api/v1",
                        "enabled_models": [
                            "openai/gpt-6.2-sol",
                            "acme/compact-vision",
                            "acme/text-only-coder",
                        ],
                    }
                }
            },
        )
        env.bump_mtime(cfg, delta=3.0)
        env.bump_mtime(auth_file, delta=3.0)

        # Hydrate catalog metadata via /_api/get_openrouter_models (with mock /models + /endpoints/zdr).
        hydrated = self._sidecar_post(
            sidecar_port,
            token,
            "get_openrouter_models",
            {"force_refresh": True},
        )
        self.assertIs(hydrated.get("zdr_fetched"), True, hydrated)
        self.assertEqual(hydrated.get("total_count"), 3, hydrated)

        # Verify fetchAvailableModels hydrates vision, MIME types, and capped maxOutputTokens.
        cat = self._fetch_catalog(proxy_port, "or-dynamic-vision")
        models = cat.get("models", {})

        sol = models.get("companion/or--openai~sgpt-6.2-sol")
        self.assertIsInstance(sol, dict, f"Missing openai/gpt-6.2-sol in {sorted(models.keys())}")
        assert isinstance(sol, dict)
        self.assertIs(sol.get("supportsImages"), True, sol)
        self.assertIs(sol.get("supportsThinking"), True, sol)
        self.assertEqual(sol.get("maxTokens"), 1_000_000, sol)
        self.assertLessEqual(sol.get("maxOutputTokens"), 128_000, sol)
        self.assertLessEqual(sol.get("maxOutputTokens"), sol["maxTokens"] // 2, sol)
        self.assertEqual(sol.get("maxOutputTokens"), 128_000, sol)
        sol_mimes = sol.get("supportedMimeTypes", {})
        for mime in ("text/plain", "image/png", "image/jpeg", "image/webp", "image/gif"):
            self.assertIs(sol_mimes.get(mime), True, f"Missing MIME {mime} in {sol_mimes}")

        compact = models.get("companion/or--acme~scompact-vision")
        self.assertIsInstance(compact, dict, f"Missing acme/compact-vision in {sorted(models.keys())}")
        assert isinstance(compact, dict)
        self.assertIs(compact.get("supportsImages"), True, compact)
        self.assertEqual(compact.get("maxTokens"), 131_072, compact)
        self.assertLessEqual(compact.get("maxOutputTokens"), 128_000, compact)
        self.assertLessEqual(compact.get("maxOutputTokens"), compact["maxTokens"] // 2, compact)
        self.assertEqual(compact.get("maxOutputTokens"), 65_536, compact)

        text_only = models.get("companion/or--acme~stext-only-coder")
        self.assertIsInstance(text_only, dict, f"Missing acme/text-only-coder in {sorted(models.keys())}")
        assert isinstance(text_only, dict)
        self.assertIs(text_only.get("supportsImages"), False, text_only)
        self.assertEqual(text_only.get("supportedMimeTypes"), {"text/plain": True}, text_only)
        self.assertEqual(text_only.get("maxTokens"), 200_000, text_only)
        self.assertEqual(text_only.get("maxOutputTokens"), 32_768, text_only)

    def test_cuj_openrouter_deepseek_canonical_alias_legacy_migration_and_tee(self) -> None:
        """Legacy DeepSeek IDs migrate/dedup to canonical deepseek-v4.1-flash while :tee stays verbatim; picker emits companion/or--deepseek-v4.1-flash-high and upstream/usage.db/quota.db record deepseek/deepseek-v4.1-flash-1214."""
        self.require_binary()
        env = self.make_env()
        or_key = "sk-or-v1-e2e-ds-alias-key"
        mock_or = self.start_mock_gemini()
        chat_calls: list[CapturedRequest] = []

        def handler(req: CapturedRequest) -> Any:
            if ":fetchAvailableModels" in req.path:
                return JsonAction(200, _sample_catalog())
            if req.path == "/api/v1/key":
                return JsonAction(200, _sample_openrouter_key_payload())
            if req.path == "/api/v1/models":
                payload = _sample_openrouter_models_payload()
                payload["data"].extend(
                    [
                        {
                            "id": "deepseek/deepseek-v4.1-flash-1214",
                            "name": "DeepSeek: V4.1 Flash",
                            "context_length": 1048576,
                            "top_provider": {"max_completion_tokens": 65536},
                            "pricing": {"prompt": "0.0000004", "completion": "0.0000016"},
                            "supported_parameters": ["reasoning", "tools"],
                            "architecture": {
                                "input_modalities": ["text", "image"],
                                "output_modalities": ["text"],
                            },
                        },
                        {
                            "id": "deepseek/deepseek-v4.1-flash:tee",
                            "name": "DeepSeek: V4.1 Flash (TEE)",
                            "context_length": 1048576,
                            "top_provider": {"max_completion_tokens": 65536},
                            "pricing": {"prompt": "0.0000004", "completion": "0.0000016"},
                            "supported_parameters": ["reasoning", "tools"],
                            "architecture": {
                                "input_modalities": ["text"],
                                "output_modalities": ["text"],
                            },
                        },
                    ]
                )
                return JsonAction(200, payload)
            if req.path == "/api/v1/chat/completions":
                if req.header("authorization") != f"Bearer {or_key}":
                    return JsonAction(401, {"error": {"code": 401, "message": "unauthorized"}})
                chat_calls.append(req)
                req_json = json.loads(req.body.decode("utf-8"))
                return JsonAction(
                    200,
                    {
                        "id": f"gen-or-ds-{len(chat_calls)}",
                        "model": req_json["model"],
                        "choices": [
                            {
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": f"ok {req_json['model']}",
                                },
                                "finish_reason": "stop",
                            }
                        ],
                        "usage": {
                            "prompt_tokens": 25,
                            "completion_tokens": 8,
                            "total_tokens": 33,
                            "cost": 0.0005,
                            "cost_details": {"upstream_inference_cost": 0.0005},
                        },
                    },
                )
            return JsonAction(404, {"error": {"code": 404, "message": f"unexpected {req.path}"}})

        mock_or.set_handler(handler)

        proxy_port = find_free_port()
        sidecar_port = find_free_port()
        while sidecar_port == proxy_port:
            sidecar_port = find_free_port()
        token = "e2e-openrouter-ds-token"

        raw_cfg = env.make_config_dict(
            listen_port=proxy_port,
            cloudcode_upstream_url=mock_or.base_url,
        )
        raw_cfg["providers"]["openrouter"] = {
            "base_url": f"{mock_or.base_url}/api/v1",
            "enabled_models": [
                "deepseek/deepseek-v4.1-flash",
                "deepseek/deepseek-v4.1-flash-1017",
                "deepseek/deepseek-v4.1-flash-1214",
                "deepseek/deepseek-v4.1-flash:tee",
            ],
        }
        cfg = env.write_config(raw_cfg)
        auth_file = env.auth_dir_for_config(cfg) / "openrouter.json"
        env._write_api_key_auth(auth_file, or_key)
        self.start_proxy(
            env,
            config_path=cfg,
            port=proxy_port,
            extra_env={
                "ANTIGRAVITY_SIDECAR_WEB_PORT": str(sidecar_port),
                "ANTIGRAVITY_SIDECAR_UI_TOKEN": token,
            },
        )
        self._wait_sidecar_ready(sidecar_port)

        # 1. get_settings & save_settings migrate + deduplicate legacy DeepSeek IDs while keeping :tee verbatim.
        snap = self._sidecar_post(sidecar_port, token, "get_settings")
        self.assertEqual(
            snap["config"]["providers"]["openrouter"]["enabled_models"],
            ["deepseek-v4.1-flash", "deepseek/deepseek-v4.1-flash:tee"],
        )

        self._sidecar_post(
            sidecar_port,
            token,
            "save_settings",
            {"providers": {"openrouter": {"timeout_secs": 600}}},
        )
        saved_cfg = json.loads(cfg.read_text(encoding="utf-8"))
        self.assertEqual(
            saved_cfg["providers"]["openrouter"]["enabled_models"],
            ["deepseek-v4.1-flash", "deepseek/deepseek-v4.1-flash:tee"],
        )

        # 2. /v1beta/models & fetchAvailableModels emit canonical OpenRouter DeepSeek + separate :tee.
        v1_models_resp = http_raw_request("127.0.0.1", proxy_port, "GET", "/v1beta/models")
        self.assertEqual(v1_models_resp.status, 200, v1_models_resp.text)
        v1_names = {
            m["name"]
            for m in v1_models_resp.json().get("models", [])
            if isinstance(m, dict) and isinstance(m.get("name"), str)
        }
        self.assertIn("models/or--deepseek-v4.1-flash", v1_names)
        self.assertIn("models/or--deepseek~sdeepseek-v4.1-flash~ctee", v1_names)
        self.assertNotIn("models/or--deepseek~sdeepseek-v4.1-flash-1214", v1_names)
        self.assertNotIn("models/or--deepseek~sdeepseek-v4.1-flash", v1_names)

        cat = self._fetch_catalog(proxy_port, "or-ds-alias")
        models_map = cat.get("models", {})
        grouped = cat.get("groupedModels", {})
        self.assertEqual(
            grouped["companion/or--deepseek-v4.1-flash"]["displayName"],
            "DeepSeek V4.1 Flash (OpenRouter)",
        )
        self.assertEqual(
            grouped["companion/or--deepseek-v4.1-flash"]["defaultThinkingSuffix"],
            "high",
        )
        ds_med = models_map["companion/or--deepseek-v4.1-flash-medium"]
        ds_high = models_map["companion/or--deepseek-v4.1-flash-high"]
        self.assertEqual(ds_med["model"], "MODEL_PLACEHOLDER_M747")
        self.assertEqual(ds_high["model"], "MODEL_PLACEHOLDER_M748")
        self.assertEqual(ds_high["modelUrl"], "gemini-api://or--deepseek-v4.1-flash~ehigh")
        self.assertTrue(
            ds_high.get("displayName", "").startswith("DeepSeek V4.1 Flash (OpenRouter)"),
            ds_high,
        )
        self.assertNotIn("1214", ds_high.get("displayName", ""))
        self.assertNotIn("1017", ds_high.get("displayName", ""))

        tee_entry = models_map.get("companion/or--deepseek~sdeepseek-v4.1-flash~ctee")
        self.assertIsInstance(tee_entry, dict, f"Missing :tee entry in {sorted(models_map.keys())}")
        assert isinstance(tee_entry, dict)
        self.assertEqual(
            tee_entry.get("modelUrl"),
            "gemini-api://or--deepseek~sdeepseek-v4.1-flash~ctee",
        )

        # 3. Canonical slug, legacy cached slug, and :tee custom modifier resolve upstream + record DBs accurately.
        for slug in (
            "or--deepseek-v4.1-flash~ehigh",
            "or--deepseek~sdeepseek-v4.1-flash~ehigh",
            "or--deepseek~sdeepseek-v4.1-flash~ctee",
        ):
            resp = http_raw_request(
                "127.0.0.1",
                proxy_port,
                "POST",
                f"/v1beta/models/{slug}:generateContent",
                headers={"Content-Type": "application/json"},
                body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}).encode("utf-8"),
            )
            self.assertEqual(resp.status, 200, f"{slug}: {resp.text}")

        self.assertEqual(len(chat_calls), 3)
        sent_bodies = [json.loads(c.body.decode("utf-8")) for c in chat_calls]
        self.assertEqual(
            [b["model"] for b in sent_bodies],
            [
                "deepseek/deepseek-v4.1-flash-1214",
                "deepseek/deepseek-v4.1-flash-1214",
                "deepseek/deepseek-v4.1-flash:tee",
            ],
        )
        self.assertEqual(sent_bodies[0].get("reasoning", {}).get("effort"), "high")
        self.assertEqual(sent_bodies[1].get("reasoning", {}).get("effort"), "high")

        _files, events = poll_usage_events(env.usage_dir, min_count=3, timeout=5.0, interval=0.02)
        self.assertEqual(len(events), 3, events)
        self.assertTrue(all(e["provider"] == "openrouter" for e in events), events)
        self.assertEqual(
            [e["model"] for e in events],
            [
                "deepseek/deepseek-v4.1-flash-1214",
                "deepseek/deepseek-v4.1-flash-1214",
                "deepseek/deepseek-v4.1-flash:tee",
            ],
        )

        quota_db = env.usage_dir / "openrouter-quota.db"
        deadline = time.monotonic() + 5.0
        cost_models: dict[str, str] = {}
        while time.monotonic() < deadline:
            if quota_db.is_file():
                try:
                    with contextlib.closing(open_usage_db_readonly(quota_db)) as conn:
                        cost_models = {
                            r[0]: r[1]
                            for r in conn.execute(
                                "SELECT response_id, model FROM openrouter_call_costs"
                            ).fetchall()
                        }
                    if all(f"gen-or-ds-{i}" in cost_models for i in (1, 2, 3)):
                        break
                except Exception:
                    pass
            time.sleep(0.02)
        self.assertEqual(cost_models.get("gen-or-ds-1"), "deepseek/deepseek-v4.1-flash-1214")
        self.assertEqual(cost_models.get("gen-or-ds-2"), "deepseek/deepseek-v4.1-flash-1214")
        self.assertEqual(cost_models.get("gen-or-ds-3"), "deepseek/deepseek-v4.1-flash:tee")
