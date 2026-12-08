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
   `M700..=M799` slots (`companion/or--*`, `gemini-api://or--*`, `(OpenRouter)`)
   without disturbing `M334..=M399` or built-ins, plus non-destructive pause
   when `enabled_models: []`.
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
                "id": "anthropic/claude-sonnet-4.6",
                "name": "Anthropic: Claude Sonnet 4.6",
                "context_length": 200000,
                "top_provider": {"max_completion_tokens": 64000},
                "pricing": {
                    "prompt": "0.000003",
                    "completion": "0.000015",
                    "input_cache_read": "0.0000003",
                    "input_cache_write": "0.00000375",
                    "request": "0",
                    "image": "0",
                },
                "supported_parameters": ["reasoning", "tools", "structured_outputs"],
                "architecture": {"input_modalities": ["text", "image"]},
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
                "architecture": {"input_modalities": ["text"]},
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
                                "model": "anthropic/claude-sonnet-4.6",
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
                                "model": "anthropic/claude-sonnet-4.6",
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
                                "model": "anthropic/claude-sonnet-4.6",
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
                                "model": "anthropic/claude-sonnet-4.6",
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
                                "model": "anthropic/claude-sonnet-4.6",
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
                            "model": "anthropic/claude-sonnet-4.6",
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
                            "model": "anthropic/claude-sonnet-4.6",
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
                            "model": "anthropic/claude-sonnet-4.6",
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
                            "anthropic/claude-sonnet-4.6",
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
        self.assertIn("models/or--anthropic~sclaude-sonnet-4.6", v1_names)
        self.assertIn("models/or--openai~so3-mini-high", v1_names)

        # 4. Streaming SSE Turn 1 (with dummy x-goog-api-key that OpenRouter MUST ignore).
        r1 = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/or--anthropic~sclaude-sonnet-4.6~ehigh:streamGenerateContent?alt=sse",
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
        self.assertEqual(body1["model"], "anthropic/claude-sonnet-4.6")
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
        self.assertEqual(last_usage["candidatesTokenCount"], 35)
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
            "/v1beta/models/or--anthropic~sclaude-sonnet-4.6~ehigh:streamGenerateContent?alt=sse",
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
        self.assertIn("anthropic/claude-sonnet-4.6", listed_ids)
        self.assertIn("openai/o3-mini-high", listed_ids)

        # 8. Verify usage.db (PRAGMA user_version == 4) recorded canonical OpenRouter rows.
        _files, events = poll_usage_events(env.usage_dir, min_count=3, timeout=5.0, interval=0.02)
        self.assertEqual(len(events), 3, events)
        self.assertTrue(all(e["provider"] == "openrouter" for e in events), events)
        self.assertTrue(all(e["source"] == "proxy" for e in events), events)
        self.assertEqual(
            [e["model"] for e in events],
            [
                "anthropic/claude-sonnet-4.6",
                "anthropic/claude-sonnet-4.6",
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
                        and "anthropic/claude-sonnet-4.6" in price_rows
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
        self.assertEqual(cost_rows["gen-or-e2e-turn1"][0], "anthropic/claude-sonnet-4.6")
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

        self.assertIn("anthropic/claude-sonnet-4.6", price_rows, price_rows)
        self.assertAlmostEqual(float(price_rows["anthropic/claude-sonnet-4.6"][0] or 0.0), 0.000003, places=9)
        self.assertAlmostEqual(float(price_rows["anthropic/claude-sonnet-4.6"][1] or 0.0), 0.000015, places=9)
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
                            "anthropic/claude-sonnet-4.6",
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
        self.assertIn("companion/or--anthropic~sclaude-sonnet-4.6-high", or_entries)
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
            or_entries["companion/or--anthropic~sclaude-sonnet-4.6-high"]["modelUrl"],
            "gemini-api://or--anthropic~sclaude-sonnet-4.6~ehigh",
        )
        self.assertEqual(
            or_entries["companion/or--openai~so3-mini-high"]["modelUrl"],
            "gemini-api://or--openai~so3-mini-high",
        )
        grouped1 = cat1.get("groupedModels", {})
        self.assertIn("companion/or--anthropic~sclaude-sonnet-4.6", grouped1)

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
