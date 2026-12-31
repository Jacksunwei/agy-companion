"""Generic OpenAI-compatible Custom Endpoints (`custom_endpoints`) opaque-box CUJs (`--suite cuj`).

Exercises the real compiled `agy-companion` binary (`serve`, Sidecar Web UI,
`models`, `doctor`, and `uninstall --purge`) against hermetic loopback mock
OpenAI-compatible and mock CloudCode servers:
1. `/v1`, `/v3`, bare-root -> `/v1` normalization, and keyless loopback routing:
   CloudCode `/v1internal:fetchAvailableModels` injects `M1200..=M1299` slots
   with `<label> (<Provider Name>)` and `gemini-api://custom--<eid>--<escaped>`,
   `/v1beta/models` exposes them, and `:streamGenerateContent` / `:generateContent`
   dispatches to `/v3/chat/completions` (Bearer) and `/v1/chat/completions`
   (keyless without `Authorization` header).
2. DeepSeek Reasoner (`preset: "deepseek"`) multi-turn `reasoning_content` +
   `tool_calls` SSE round-trip through live proxy, recording `"custom:<eid>"`
   and clean upstream model ID in `usage.db` and `/api/stats` with zero
   prompt/completion/thought retention (`C1`).
3. Sidecar UI `/_api/{discover_custom_models,test_custom_endpoint,save_custom_endpoint,delete_custom_endpoint}`:
   S2/S7 guards, `/models` 200 discovery with non-chat filtering, 404 manual
   fallback without upstream error body leakage, `0600` `auth/custom-<id>.json`
   in `0700` `auth/` with zero secrets in `config.json` / `get_settings`, and
   clean deletion + key removal.
4. Zero-restart hot-reload (via `/_api/save_custom_endpoint`, live
   `auth/custom-<id>.json` edit, and `/_api/delete_custom_endpoint`),
   `S3` remote `http://` rejection, `models --json`, `doctor --json` (passes
   keyless loopback, warns missing remote key, fails `0644` perms), and
   `uninstall --purge` removing `auth/custom-<id>.json`.
"""

from __future__ import annotations

import json
import os
import stat
import time
from pathlib import Path
from typing import Any

from harness import (
    CompanionProcess,
    E2ETestCase,
    HttpResponse,
    extract_models_list,
    find_free_port,
    http_raw_request,
    poll_stats,
    poll_usage_events,
    read_usage_raw_bytes,
    run_cli,
)
from mock_gemini import (
    CapturedRequest,
    JsonAction,
    SseStreamAction,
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


def _openai_sse_chunk(payload: dict[str, Any]) -> bytes:
    encoded = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return b"data: " + encoded + b"\n\n"


class TestCujCustomEndpoints(E2ETestCase):
    SUITE = "cuj"
    FEATURE = "CUSTOM_ENDPOINTS"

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
        token: str = "e2e-custom-ep-sidecar-token",
        raw_config: dict[str, Any] | None = None,
    ) -> tuple[Path, int, int, str, CompanionProcess]:
        proxy_port = find_free_port()
        sidecar_port = find_free_port()
        while sidecar_port == proxy_port:
            sidecar_port = find_free_port()
        cfg_dict = raw_config if raw_config is not None else env.make_config_dict(
            listen_port=proxy_port,
            cloudcode_upstream_url=cloudcode_upstream_url,
        )
        cfg_dict["proxy"]["port"] = proxy_port
        if cloudcode_upstream_url is not None:
            cfg_dict["cloudcode"] = {"upstream": cloudcode_upstream_url}
        cfg = env.write_config(cfg_dict)
        proc = self.start_proxy(
            env,
            config_path=cfg,
            port=proxy_port,
            extra_env={
                "ANTIGRAVITY_SIDECAR_WEB_PORT": str(sidecar_port),
                "ANTIGRAVITY_SIDECAR_UI_TOKEN": token,
            },
        )
        self._wait_sidecar_ready(sidecar_port)
        return cfg, proxy_port, sidecar_port, token, proc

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

    def _poll_v1beta_models(
        self,
        proxy_port: int,
        *,
        expected_present: set[str] | None = None,
        expected_absent: set[str] | None = None,
        timeout: float = 5.0,
    ) -> set[str]:
        deadline = time.monotonic() + timeout
        last_names: set[str] = set()
        while True:
            resp = http_raw_request("127.0.0.1", proxy_port, "GET", "/v1beta/models", timeout=2.0)
            if resp.status == 200:
                names = {
                    m["name"]
                    for m in resp.json().get("models", [])
                    if isinstance(m, dict) and isinstance(m.get("name"), str)
                }
                last_names = names
                present_ok = expected_present is None or expected_present.issubset(names)
                absent_ok = expected_absent is None or expected_absent.isdisjoint(names)
                if present_ok and absent_ok:
                    return names
            if time.monotonic() >= deadline:
                self.fail(
                    f"/v1beta/models did not converge within {timeout}s: "
                    f"expected_present={expected_present}, expected_absent={expected_absent}, got={sorted(last_names)}"
                )
            time.sleep(0.03)

    def test_cuj_custom_endpoints_v1_v3_bare_root_and_keyless_routing(self) -> None:
        """CUJ 1: /v3 authenticated + bare-root keyless loopback (/v1) inject M1200..=M1299 catalog, /v1beta/models, and route streaming/unary."""
        self.require_binary()
        env = self.make_env()

        v3_key = "sk-custom-v3-e2e-key"
        mock_v3 = self.start_mock_gemini()
        mock_v1 = self.start_mock_gemini()
        cloudcode_mock = self.start_mock_gemini()

        v3_calls: list[CapturedRequest] = []
        v1_calls: list[CapturedRequest] = []

        def v3_handler(req: CapturedRequest) -> Any:
            if req.path == "/v3/chat/completions":
                if req.header("authorization") != f"Bearer {v3_key}":
                    return JsonAction(401, {"error": {"message": "bad v3 auth"}})
                v3_calls.append(req)
                body = json.loads(req.body.decode("utf-8"))
                if body.get("stream"):
                    return SseStreamAction(
                        status=200,
                        chunks=[
                            _openai_sse_chunk(
                                {
                                    "id": "chatcmpl-v3-stream",
                                    "model": body["model"],
                                    "choices": [
                                        {
                                            "index": 0,
                                            "delta": {"role": "assistant", "content": "Hello from /v3 stream"},
                                        }
                                    ],
                                }
                            ),
                            _openai_sse_chunk(
                                {
                                    "id": "chatcmpl-v3-stream",
                                    "model": body["model"],
                                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                                    "usage": {"prompt_tokens": 18, "completion_tokens": 6, "total_tokens": 24},
                                }
                            ),
                            b"data: [DONE]\n\n",
                        ],
                    )
                return JsonAction(
                    200,
                    {
                        "id": "chatcmpl-v3-unary",
                        "model": body["model"],
                        "choices": [
                            {
                                "index": 0,
                                "message": {"role": "assistant", "content": "Hello from /v3 unary"},
                                "finish_reason": "stop",
                            }
                        ],
                        "usage": {"prompt_tokens": 12, "completion_tokens": 4, "total_tokens": 16},
                    },
                )
            return JsonAction(404, {"error": f"unexpected v3 path {req.path}"})

        def v1_handler(req: CapturedRequest) -> Any:
            if req.path == "/v1/chat/completions":
                v1_calls.append(req)
                if req.header("authorization") is not None:
                    return JsonAction(400, {"error": "keyless endpoint must not send Authorization"})
                body = json.loads(req.body.decode("utf-8"))
                if body.get("stream"):
                    return SseStreamAction(
                        status=200,
                        chunks=[
                            _openai_sse_chunk(
                                {
                                    "id": "chatcmpl-v1-stream",
                                    "model": body["model"],
                                    "choices": [
                                        {
                                            "index": 0,
                                            "delta": {"role": "assistant", "content": "Keyless /v1 stream ok"},
                                        }
                                    ],
                                }
                            ),
                            _openai_sse_chunk(
                                {
                                    "id": "chatcmpl-v1-stream",
                                    "model": body["model"],
                                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                                    "usage": {"prompt_tokens": 15, "completion_tokens": 5, "total_tokens": 20},
                                }
                            ),
                            b"data: [DONE]\n\n",
                        ],
                    )
                return JsonAction(
                    200,
                    {
                        "id": "chatcmpl-v1-unary",
                        "model": body["model"],
                        "choices": [
                            {
                                "index": 0,
                                "message": {"role": "assistant", "content": "Keyless /v1 unary ok"},
                                "finish_reason": "stop",
                            }
                        ],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14},
                    },
                )
            return JsonAction(404, {"error": f"unexpected v1 path {req.path}"})

        mock_v3.set_handler(v3_handler)
        mock_v1.set_handler(v1_handler)
        cloudcode_mock.set_handler(
            lambda req: JsonAction(200, _sample_catalog())
            if ":fetchAvailableModels" in req.path
            else JsonAction(404, {"error": f"unexpected cc path {req.path}"})
        )

        cfg, proxy_port, sidecar_port, token, _proc = self._start_serve_with_sidecar(
            env,
            cloudcode_upstream_url=cloudcode_mock.base_url,
        )
        auth_file = env.auth_dir_for_config(cfg) / "custom-volc-v3.json"

        # 1. Configure /v3 authenticated endpoint and bare-root keyless loopback endpoint.
        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "volc-v3",
                "name": "Volc V3",
                "base_url": f"{mock_v3.base_url}/v3",
                "enabled": True,
                "enabled_models": ["ep-v3-model"],
                "manual_models": [{"id": "ep-v3-model", "display_name": "Ark V3 Pro"}],
                "api_key": {"set": v3_key},
            },
        )
        snap2 = self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "local-gw",
                "name": "Local GW",
                "base_url": mock_v1.base_url,
                "enabled": True,
                "enabled_models": ["meta/llama-3.3:70b"],
            },
        )
        eps = snap2["config"]["providers"]["custom_endpoints"]
        self.assertEqual(len(eps), 2)
        by_id = {ep["id"]: ep for ep in eps}
        self.assertEqual(by_id["volc-v3"]["base_url"], f"{mock_v3.base_url}/v3")
        self.assertIs(by_id["volc-v3"]["api_key_configured"], True)
        self.assertEqual(by_id["local-gw"]["base_url"], f"{mock_v1.base_url}/v1")
        self.assertIs(by_id["local-gw"]["api_key_configured"], False)

        env.bump_mtime(cfg, delta=3.0)
        env.bump_mtime(auth_file, delta=3.0)

        # 2. Verify /v1beta/models and /v1internal:fetchAvailableModels injection.
        expected_v3_v1beta = "models/custom--volc-v3--ep-v3-model"
        expected_v1_v1beta = "models/custom--local-gw--meta~sllama-3.3~c70b"
        self._poll_v1beta_models(
            proxy_port,
            expected_present={expected_v3_v1beta, expected_v1_v1beta},
        )

        cat = self._fetch_catalog(proxy_port, "cuj1-catalog")
        models_map = cat.get("models", {})
        self.assertEqual(models_map["gemini-4-carbon-high"]["model"], "MODEL_PLACEHOLDER_M427")

        v3_entry = models_map.get("companion/custom--volc-v3--ep-v3-model")
        v1_entry = models_map.get("companion/custom--local-gw--meta~sllama-3.3~c70b")
        self.assertIsInstance(v3_entry, dict, f"Missing v3 catalog entry in {sorted(models_map.keys())}")
        self.assertIsInstance(v1_entry, dict, f"Missing v1 catalog entry in {sorted(models_map.keys())}")
        assert isinstance(v3_entry, dict) and isinstance(v1_entry, dict)

        self.assertEqual(v3_entry["displayName"], "Ark V3 Pro (Volc V3)")
        self.assertEqual(v3_entry["modelUrl"], "gemini-api://custom--volc-v3--ep-v3-model")
        self.assertEqual(v1_entry["displayName"], "meta/llama-3.3:70b (Local GW)")
        self.assertEqual(v1_entry["modelUrl"], "gemini-api://custom--local-gw--meta~sllama-3.3~c70b")

        valid_m1200 = {f"MODEL_PLACEHOLDER_M{i}" for i in range(1200, 1300)}
        self.assertIn(v3_entry["model"], valid_m1200)
        self.assertIn(v1_entry["model"], valid_m1200)
        self.assertNotEqual(v3_entry["model"], v1_entry["model"])

        # 3. Verify :streamGenerateContent and :generateContent routing for both /v3 and keyless /v1.
        r_v3_stream = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--volc-v3--ep-v3-model:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "Hi v3"}]}]}).encode("utf-8"),
        )
        self.assertEqual(r_v3_stream.status, 200, r_v3_stream.text)
        self.assertIn("Hello from /v3 stream", r_v3_stream.text)

        r_v1_unary = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--local-gw--meta~sllama-3.3~c70b:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "Hi v1"}]}]}).encode("utf-8"),
        )
        self.assertEqual(r_v1_unary.status, 200, r_v1_unary.text)
        self.assertEqual(
            r_v1_unary.json()["candidates"][0]["content"]["parts"][0]["text"],
            "Keyless /v1 unary ok",
        )

        r_v1_stream = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--local-gw--meta~sllama-3.3~c70b:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "Hi v1 stream"}]}]}).encode("utf-8"),
        )
        self.assertEqual(r_v1_stream.status, 200, r_v1_stream.text)
        self.assertIn("Keyless /v1 stream ok", r_v1_stream.text)

        r_v3_unary = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--volc-v3--ep-v3-model:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "Hi v3 unary"}]}]}).encode("utf-8"),
        )
        self.assertEqual(r_v3_unary.status, 200, r_v3_unary.text)
        self.assertEqual(
            r_v3_unary.json()["candidates"][0]["content"]["parts"][0]["text"],
            "Hello from /v3 unary",
        )

        self.assertEqual(len(v3_calls), 2)
        self.assertTrue(all(c.path == "/v3/chat/completions" for c in v3_calls))
        self.assertTrue(all(c.header("authorization") == f"Bearer {v3_key}" for c in v3_calls))
        self.assertEqual(json.loads(v3_calls[0].body.decode("utf-8"))["model"], "ep-v3-model")

        self.assertEqual(len(v1_calls), 2)
        self.assertTrue(all(c.path == "/v1/chat/completions" for c in v1_calls))
        self.assertTrue(all(c.header("authorization") is None for c in v1_calls))
        self.assertEqual(json.loads(v1_calls[0].body.decode("utf-8"))["model"], "meta/llama-3.3:70b")

    def test_cuj_custom_endpoints_deepseek_reasoner_multiturn_and_zero_retention(self) -> None:
        """CUJ 2: DeepSeek Reasoner echoes reasoning_content on Turn 2 tool_calls, attributes custom:<eid> in usage.db & /api/stats, and obeys C1 zero retention."""
        self.require_binary()
        env = self.make_env()

        ds_key = "sk-deepseek-reasoner-e2e-key"
        prompt_canary = "C1_PROMPT_CANARY_ALPHA_9182"
        thought_canary = "C1_THOUGHT_CANARY_BETA_7364"
        comp_canary = "C1_COMPLETION_CANARY_GAMMA_5521"
        tool_canary = "C1_TOOL_CANARY_DELTA_3391"
        final_canary = "C1_FINAL_CANARY_OMEGA_4402"

        mock_ds = self.start_mock_gemini()
        chat_bodies: list[dict[str, Any]] = []

        def ds_handler(req: CapturedRequest) -> Any:
            if req.path != "/v1/chat/completions":
                return JsonAction(404, {"error": f"unexpected path {req.path}"})
            if req.header("authorization") != f"Bearer {ds_key}":
                return JsonAction(401, {"error": "unauthorized"})
            body = json.loads(req.body.decode("utf-8"))
            chat_bodies.append(body)

            if len(chat_bodies) == 1:
                return SseStreamAction(
                    status=200,
                    chunks=[
                        _openai_sse_chunk(
                            {
                                "id": "ds-turn-1",
                                "model": "deepseek-reasoner",
                                "choices": [
                                    {
                                        "index": 0,
                                        "delta": {
                                            "role": "assistant",
                                            "reasoning_content": thought_canary,
                                        },
                                    }
                                ],
                            }
                        ),
                        _openai_sse_chunk(
                            {
                                "id": "ds-turn-1",
                                "model": "deepseek-reasoner",
                                "choices": [
                                    {
                                        "index": 0,
                                        "delta": {
                                            "content": comp_canary,
                                            "tool_calls": [
                                                {
                                                    "index": 0,
                                                    "id": "call_ds_1",
                                                    "type": "function",
                                                    "function": {
                                                        "name": "read_file",
                                                        "arguments": '{"path":"notes.txt"}',
                                                    },
                                                }
                                            ],
                                        },
                                    }
                                ],
                            }
                        ),
                        _openai_sse_chunk(
                            {
                                "id": "ds-turn-1",
                                "model": "deepseek-reasoner",
                                "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
                            }
                        ),
                        _openai_sse_chunk(
                            {
                                "id": "ds-turn-1",
                                "model": "deepseek-reasoner",
                                "choices": [],
                                "usage": {
                                    "prompt_tokens": 110,
                                    "completion_tokens": 45,
                                    "total_tokens": 155,
                                    "completion_tokens_details": {"reasoning_tokens": 20},
                                },
                            }
                        ),
                        b"data: [DONE]\n\n",
                    ],
                )

            # Turn 2: assert assistant tool_calls message carries reasoning_content.
            msgs = body.get("messages", [])
            assistant_msgs = [m for m in msgs if m.get("role") == "assistant" and m.get("tool_calls")]
            if not assistant_msgs or assistant_msgs[0].get("reasoning_content") != thought_canary:
                return JsonAction(
                    400,
                    {
                        "error": {
                            "message": f"Missing reasoning_content on Turn 2 assistant tool_calls message: {msgs}"
                        }
                    },
                )
            return SseStreamAction(
                status=200,
                chunks=[
                    _openai_sse_chunk(
                        {
                            "id": "ds-turn-2",
                            "model": "deepseek-reasoner",
                            "choices": [
                                {
                                    "index": 0,
                                    "delta": {"role": "assistant", "content": final_canary},
                                }
                            ],
                        }
                    ),
                    _openai_sse_chunk(
                        {
                            "id": "ds-turn-2",
                            "model": "deepseek-reasoner",
                            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                        }
                    ),
                    _openai_sse_chunk(
                        {
                            "id": "ds-turn-2",
                            "model": "deepseek-reasoner",
                            "choices": [],
                            "usage": {"prompt_tokens": 160, "completion_tokens": 20, "total_tokens": 180},
                        }
                    ),
                    b"data: [DONE]\n\n",
                ],
            )

        mock_ds.set_handler(ds_handler)

        cfg, proxy_port, sidecar_port, token, _proc = self._start_serve_with_sidecar(env)
        auth_file = env.auth_dir_for_config(cfg) / "custom-ds-prod.json"

        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "ds-prod",
                "name": "DeepSeek",
                "base_url": mock_ds.base_url,
                "preset": "deepseek",
                "enabled": True,
                "enabled_models": ["deepseek-reasoner"],
                "api_key": {"set": ds_key},
            },
        )
        env.bump_mtime(cfg, delta=3.0)
        env.bump_mtime(auth_file, delta=3.0)
        self._poll_v1beta_models(proxy_port, expected_present={"models/custom--ds-prod--deepseek-reasoner"})

        # Turn 1 SSE
        r1 = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--ds-prod--deepseek-reasoner:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {
                    "contents": [{"role": "user", "parts": [{"text": prompt_canary}]}],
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
        parts1 = [
            p
            for frame in frames1
            for cand in frame.get("candidates", [])
            for p in cand.get("content", {}).get("parts", [])
        ]
        self.assertTrue(
            any(p.get("thought") is True and thought_canary in p.get("text", "") for p in parts1),
            f"Expected thought part in Turn 1 SSE: {parts1}",
        )
        fc_parts = [p["functionCall"] for p in parts1 if "functionCall" in p]
        self.assertEqual(len(fc_parts), 1, parts1)
        self.assertEqual(fc_parts[0]["id"], "call_ds_1")
        self.assertEqual(fc_parts[0]["name"], "read_file")

        # Turn 2 SSE echoing Turn 1 thought + functionCall + functionResponse
        r2 = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--ds-prod--deepseek-reasoner:streamGenerateContent?alt=sse",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {
                    "contents": [
                        {"role": "user", "parts": [{"text": prompt_canary}]},
                        {
                            "role": "model",
                            "parts": [
                                {"thought": True, "text": thought_canary},
                                {"text": comp_canary},
                                {
                                    "functionCall": {
                                        "id": "call_ds_1",
                                        "name": "read_file",
                                        "args": {"path": "notes.txt"},
                                    }
                                },
                            ],
                        },
                        {
                            "role": "user",
                            "parts": [
                                {
                                    "functionResponse": {
                                        "id": "call_ds_1",
                                        "name": "read_file",
                                        "response": {"content": tool_canary},
                                    }
                                }
                            ],
                        },
                    ]
                }
            ).encode("utf-8"),
        )
        self.assertEqual(r2.status, 200, r2.text)
        self.assertIn(final_canary, r2.text)

        self.assertEqual(len(chat_bodies), 2)
        turn2_msgs = chat_bodies[1]["messages"]
        self.assertEqual([m["role"] for m in turn2_msgs], ["user", "assistant", "tool"])
        self.assertEqual(turn2_msgs[1]["reasoning_content"], thought_canary)
        self.assertEqual(turn2_msgs[2]["tool_call_id"], "call_ds_1")

        # Verify usage.db and /api/stats record custom:ds-prod and deepseek-reasoner.
        _files, events = poll_usage_events(env.usage_dir, min_count=2, timeout=5.0, interval=0.02)
        self.assertEqual(len(events), 2, events)
        self.assertTrue(all(e["provider"] == "custom:ds-prod" for e in events), events)
        self.assertTrue(all(e["model"] == "deepseek-reasoner" for e in events), events)
        self.assertTrue(all(e["source"] == "proxy" for e in events), events)

        stats = poll_stats(proxy_port, min_requests=2, timeout=5.0, interval=0.02)
        self.assertEqual(stats["usage"]["requests"], 2)
        self.assertTrue(
            any(
                m["provider"] == "custom:ds-prod" and m["model"] == "deepseek-reasoner"
                for m in stats.get("by_model", [])
            ),
            stats,
        )

        # C1 zero prompt/completion/thought/secret retention across usage.db, config.json, and /api/stats.
        raw_usage = read_usage_raw_bytes(env.usage_dir)
        raw_cfg = cfg.read_bytes()
        raw_stats = json.dumps(stats).encode("utf-8")
        for canary in (prompt_canary, thought_canary, comp_canary, tool_canary, final_canary, ds_key):
            canary_b = canary.encode("utf-8")
            self.assertNotIn(canary_b, raw_usage, f"C1 leak of {canary!r} in usage.db")
            self.assertNotIn(canary_b, raw_cfg, f"Leak of {canary!r} in config.json")
            self.assertNotIn(canary_b, raw_stats, f"C1 leak of {canary!r} in /api/stats")

    def test_cuj_custom_endpoints_sidecar_crud_discovery_fallback_and_perms(self) -> None:
        """CUJ 3: Sidecar /_api/* S2/S7 guards, /models 200 discovery + filter, 404 fallback, 0600 perms, redaction, and deletion."""
        self.require_binary()
        env = self.make_env()

        mock_disc = self.start_mock_gemini()
        mock_404 = self.start_mock_gemini()
        mock_401 = self.start_mock_gemini()

        transient_key = "sk-transient-probe-key-01"
        saved_key_1 = "sk-saved-ep1-secret-1111"
        saved_key_2 = "sk-saved-ep2-secret-2222"
        leak_sentinel = "INTERNAL_UPSTREAM_BODY_LEAK_9911"

        mock_disc.set_handler(
            lambda req: JsonAction(
                200,
                {
                    "data": [
                        {"id": "deepseek-chat", "context_length": 128000},
                        {"id": "deepseek-reasoner", "context_length": 128000},
                        {"id": "text-embedding-3-large"},
                        {"id": "whisper-1"},
                        {"id": "dall-e-3"},
                        {"id": "omni-moderation-latest"},
                    ]
                },
            )
            if req.path == "/v1/models" and req.header("authorization") == f"Bearer {transient_key}"
            else JsonAction(401, {"error": leak_sentinel})
        )
        mock_404.set_handler(lambda _req: JsonAction(404, {"error": leak_sentinel}))
        mock_401.set_handler(lambda _req: JsonAction(401, {"error": leak_sentinel}))

        cfg, _proxy_port, sidecar_port, token, _proc = self._start_serve_with_sidecar(env)
        auth_file_1 = env.auth_dir_for_config(cfg) / "custom-ep-one.json"
        auth_file_2 = env.auth_dir_for_config(cfg) / "custom-ep-two.json"

        # 1. S2 / S7 guards across all 4 custom endpoint sidecar routes.
        for endpoint in (
            "save_custom_endpoint",
            "delete_custom_endpoint",
            "discover_custom_models",
            "test_custom_endpoint",
        ):
            self.assertEqual(self._sidecar_request(sidecar_port, "POST", endpoint, token="").status, 401)
            self.assertEqual(self._sidecar_request(sidecar_port, "POST", endpoint, token="bad").status, 401)
            self.assertEqual(
                self._sidecar_request(
                    sidecar_port, "POST", endpoint, token=token, content_type="text/plain"
                ).status,
                415,
            )
            self.assertEqual(
                self._sidecar_request(
                    sidecar_port, "GET", endpoint, token=token, content_type=None
                ).status,
                405,
            )
            self.assertEqual(
                self._sidecar_request(
                    sidecar_port,
                    "POST",
                    endpoint,
                    token=token,
                    body=json.dumps({"unknown_extra": True}).encode("utf-8"),
                ).status,
                400,
            )

        # 2. discover_custom_models: 200 filters non-chat models, does not persist transient key.
        disc_ok = self._sidecar_post(
            sidecar_port,
            token,
            "discover_custom_models",
            {"base_url": mock_disc.base_url, "api_key": {"set": transient_key}},
        )
        self.assertIs(disc_ok["supported"], True, disc_ok)
        self.assertEqual(disc_ok["normalized_base_url"], f"{mock_disc.base_url}/v1")
        disc_ids = [m["id"] for m in disc_ok["models"]]
        self.assertEqual(disc_ids, ["deepseek-chat", "deepseek-reasoner"])
        self.assertFalse(auth_file_1.exists(), "transient discovery probe must not write auth/custom-ep-one.json")
        self.assertFalse(auth_file_2.exists(), "transient discovery probe must not write auth/custom-ep-two.json")

        # 3. discover_custom_models: 404 returns supported=False without leaking upstream error body.
        disc_404 = self._sidecar_post(
            sidecar_port,
            token,
            "discover_custom_models",
            {"base_url": mock_404.base_url},
        )
        self.assertIs(disc_404["supported"], False, disc_404)
        self.assertEqual(disc_404["models"], [])
        self.assertNotIn(leak_sentinel, json.dumps(disc_404))

        # 4. test_custom_endpoint: 200 ok, 404 reachable non-blocking, 401 sanitized fail.
        t_ok = self._sidecar_post(
            sidecar_port,
            token,
            "test_custom_endpoint",
            {"base_url": mock_disc.base_url, "api_key": {"set": transient_key}},
        )
        self.assertIs(t_ok["ok"], True, t_ok)
        self.assertIs(t_ok["discovery_supported"], True, t_ok)
        self.assertEqual(t_ok["models_found"], 2)

        t_404 = self._sidecar_post(
            sidecar_port,
            token,
            "test_custom_endpoint",
            {"base_url": mock_404.base_url},
        )
        self.assertIs(t_404["ok"], True, t_404)
        self.assertIs(t_404["discovery_supported"], False, t_404)
        self.assertNotIn(leak_sentinel, json.dumps(t_404))

        t_401 = self._sidecar_post(
            sidecar_port,
            token,
            "test_custom_endpoint",
            {"base_url": mock_401.base_url, "api_key": {"set": "sk-wrong"}},
        )
        self.assertIs(t_401["ok"], False, t_401)
        self.assertNotIn(leak_sentinel, json.dumps(t_401))

        # 5. save_custom_endpoint writes 0600 auth/custom-<id>.json, redacts secrets, saves manual_models.
        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "ep-one",
                "name": "Endpoint One",
                "base_url": mock_404.base_url,
                "enabled": True,
                "enabled_models": ["manual-model-1"],
                "manual_models": [{"id": "manual-model-1", "display_name": "Manual Model One"}],
                "api_key": {"set": saved_key_1},
            },
        )
        snap_both = self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "ep-two",
                "name": "Endpoint Two",
                "base_url": mock_disc.base_url,
                "enabled": True,
                "enabled_models": ["deepseek-chat"],
                "api_key": {"set": saved_key_2},
            },
        )
        self.assertTrue(auth_file_1.is_file(), "auth/custom-ep-one.json must exist")
        self.assertTrue(auth_file_2.is_file(), "auth/custom-ep-two.json must exist")
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(os.lstat(auth_file_1.parent).st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(os.lstat(auth_file_1).st_mode), 0o600)
            self.assertEqual(stat.S_IMODE(os.lstat(auth_file_2).st_mode), 0o600)

        cfg_raw = cfg.read_text(encoding="utf-8")
        self.assertNotIn(saved_key_1, cfg_raw)
        self.assertNotIn(saved_key_2, cfg_raw)
        snap_get = self._sidecar_post(sidecar_port, token, "get_settings")
        for payload in (snap_both, snap_get):
            dumped = json.dumps(payload)
            self.assertNotIn(saved_key_1, dumped)
            self.assertNotIn(saved_key_2, dumped)
            by_id = {ep["id"]: ep for ep in payload["config"]["providers"]["custom_endpoints"]}
            self.assertIs(by_id["ep-one"]["api_key_configured"], True)
            self.assertTrue(by_id["ep-one"].get("api_key_hint"))
            self.assertIs(by_id["ep-two"]["api_key_configured"], True)

        # Invalid save_custom_endpoint (bad id) leaves existing auth/custom-<id>.json intact.
        bad_save = self._sidecar_request(
            sidecar_port,
            "POST",
            "save_custom_endpoint",
            token=token,
            body=json.dumps(
                {
                    "id": "bad--id",
                    "name": "Bad",
                    "base_url": mock_disc.base_url,
                    "api_key": {"set": "sk-should-not-write"},
                }
            ).encode("utf-8"),
        )
        self.assertEqual(bad_save.status, 400, bad_save.text)
        self.assertEqual(json.loads(auth_file_1.read_text(encoding="utf-8"))["api_key"], saved_key_1)
        self.assertEqual(json.loads(auth_file_2.read_text(encoding="utf-8"))["api_key"], saved_key_2)

        # 6. delete_custom_endpoint removes ep-one's file while keeping ep-two's file, then removes ep-two's file.
        del1 = self._sidecar_post(sidecar_port, token, "delete_custom_endpoint", {"id": "ep-one"})
        self.assertEqual([e["id"] for e in del1["config"]["providers"]["custom_endpoints"]], ["ep-two"])
        self.assertFalse(auth_file_1.exists(), "deleting ep-one must remove auth/custom-ep-one.json")
        self.assertEqual(json.loads(auth_file_2.read_text(encoding="utf-8"))["api_key"], saved_key_2)

        del2 = self._sidecar_post(sidecar_port, token, "delete_custom_endpoint", {"id": "ep-two"})
        self.assertEqual(del2["config"]["providers"].get("custom_endpoints", []), [])
        self.assertFalse(auth_file_2.exists(), "deleting ep-two must remove auth/custom-ep-two.json")

    def test_cuj_custom_endpoints_hot_reload_s3_cli_and_purge(self) -> None:
        """CUJ 4: Zero-restart hot-reload, S3 remote http:// rejection, models --json, doctor --json, and uninstall --purge."""
        binary = self.require_binary()
        env = self.make_env()
        self.register_pidfile_cleanup(env=env)

        key_v1 = "sk-hr-key-v1"
        key_v2 = "sk-hr-key-v2"
        seen_auth: list[str | None] = []
        mock_hr = self.start_mock_gemini()

        def hr_handler(req: CapturedRequest) -> Any:
            if req.path == "/v1/chat/completions":
                seen_auth.append(req.header("authorization"))
                body = json.loads(req.body.decode("utf-8"))
                return JsonAction(
                    200,
                    {
                        "id": "hr-1",
                        "model": body["model"],
                        "choices": [
                            {
                                "index": 0,
                                "message": {"role": "assistant", "content": "hr-ok"},
                                "finish_reason": "stop",
                            }
                        ],
                        "usage": {"prompt_tokens": 8, "completion_tokens": 2, "total_tokens": 10},
                    },
                )
            return JsonAction(404, {"error": f"unexpected {req.path}"})

        mock_hr.set_handler(hr_handler)

        cfg, proxy_port, sidecar_port, token, proc = self._start_serve_with_sidecar(env)
        auth_file = env.auth_dir_for_config(cfg) / "custom-hr-ep.json"

        # 1. S3 rejection on remote http:// and invalid URLs across sidecar routes.
        for bad_url in (
            "http://api.deepseek.com/v1",
            "http://[::1]:4000/v1",
            "https://user:pass@api.deepseek.com/v1",
            "https://api.deepseek.com/v1?token=1",
        ):
            for route, extra in (
                ("save_custom_endpoint", {"id": "bad-s3", "name": "Bad S3"}),
                ("discover_custom_models", {}),
                ("test_custom_endpoint", {}),
            ):
                r_bad = self._sidecar_request(
                    sidecar_port,
                    "POST",
                    route,
                    token=token,
                    body=json.dumps({"base_url": bad_url, **extra}).encode("utf-8"),
                )
                self.assertEqual(r_bad.status, 400, f"{route} must reject {bad_url}: {r_bad.text}")

        # 2. Hot-reload via save_custom_endpoint, live auth/custom-<id>.json edit, and delete without proxy restart.
        self._poll_v1beta_models(proxy_port, expected_absent={"models/custom--hr-ep--hr-model"})

        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "hr-ep",
                "name": "Hot Reload",
                "base_url": mock_hr.base_url,
                "enabled": True,
                "enabled_models": ["hr-model"],
                "api_key": {"set": key_v1},
            },
        )
        env.bump_mtime(cfg, delta=3.0)
        env.bump_mtime(auth_file, delta=3.0)
        self._poll_v1beta_models(proxy_port, expected_present={"models/custom--hr-ep--hr-model"})

        r_k1 = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--hr-ep--hr-model:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "hr 1"}]}]}).encode("utf-8"),
        )
        self.assertEqual(r_k1.status, 200, r_k1.text)
        self.assertEqual(seen_auth[-1], f"Bearer {key_v1}")

        # Live edit auth/custom-hr-ep.json directly on disk + bump mtime (no restart).
        auth_json = json.loads(auth_file.read_text(encoding="utf-8"))
        auth_json["api_key"] = key_v2
        env.write_config(json.dumps(auth_json, indent=2) + "\n", mode=0o600, path=auth_file)
        env.bump_mtime(auth_file, delta=6.0)

        r_k2 = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--hr-ep--hr-model:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "hr 2"}]}]}).encode("utf-8"),
        )
        self.assertEqual(r_k2.status, 200, r_k2.text)
        self.assertEqual(seen_auth[-1], f"Bearer {key_v2}")

        # Delete custom endpoint -> hot-reloads removal from /v1beta/models and returns 400 on dispatch.
        self._sidecar_post(sidecar_port, token, "delete_custom_endpoint", {"id": "hr-ep"})
        env.bump_mtime(cfg, delta=9.0)
        self._poll_v1beta_models(proxy_port, expected_absent={"models/custom--hr-ep--hr-model"})
        r_gone = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--hr-ep--hr-model:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "gone"}]}]}).encode("utf-8"),
        )
        self.assertEqual(r_gone.status, 400, r_gone.text)

        # 3. Configure keyless loopback + disabled endpoint for CLI `models --json` and `doctor --json`.
        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "local-loop",
                "name": "Local Loop",
                "base_url": mock_hr.base_url,
                "enabled": True,
                "enabled_models": ["qwen3-coder"],
                "manual_models": [{"id": "qwen3-coder", "display_name": "Qwen3 Coder"}],
            },
        )
        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "paused-ep",
                "name": "Paused EP",
                "base_url": "https://api.example.com/v1",
                "enabled": False,
                "enabled_models": ["hidden-model"],
            },
        )

        cli_env = env.build_env(extra={"SHELL": "/bin/zsh", "ZDOTDIR": str(env.home_dir)})
        models_cli = run_cli(
            [str(binary), "models", "--json", "--config", str(cfg), "--port", str(proxy_port)],
            env=cli_env,
        )
        self.assertEqual(models_cli.returncode, 0, models_cli.stderr)
        custom_models = extract_models_list(models_cli.json_stdout())
        by_url = {m["modelName"]: m["label"] for m in custom_models}
        expected_url = f"gemini-api://http://127.0.0.1:{proxy_port}/models/custom--local-loop--qwen3-coder"
        self.assertEqual(by_url.get(expected_url), "Qwen3 Coder (Local Loop)")
        self.assertNotIn(
            f"gemini-api://http://127.0.0.1:{proxy_port}/models/custom--paused-ep--hidden-model",
            by_url,
        )

        # Keyless loopback passes `doctor --json` cleanly with zero cloud API keys.
        doc_loop = run_cli(
            [str(binary), "doctor", "--json", "--config", str(cfg)],
            env=cli_env,
        )
        self.assertEqual(doc_loop.returncode, 0, doc_loop.stderr)
        doc_loop_json = doc_loop.json_stdout()
        self.assertIs(doc_loop_json["ok"], True, doc_loop_json)
        checks_loop = {c["name"]: c for c in doc_loop_json["checks"]}
        self.assertEqual(checks_loop["auth_custom_endpoints"]["status"], "pass")
        self.assertEqual(checks_loop["provider_auth"]["status"], "pass")

        # Save an authenticated endpoint to materialize auth/custom-purge-ep.json for perms & purge checks.
        auth_file = env.auth_dir_for_config(cfg) / "custom-purge-ep.json"
        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "purge-ep",
                "name": "Purge EP",
                "base_url": "https://api.example.com/v1",
                "enabled": True,
                "enabled_models": ["m-1"],
                "api_key": {"set": "sk-purge-test-key"},
            },
        )
        self.assertTrue(auth_file.is_file())

        if os.name != "nt":
            os.chmod(auth_file, 0o644)
            doc_bad_perm = run_cli(
                [str(binary), "doctor", "--json", "--config", str(cfg)],
                env=cli_env,
            )
            self.assertNotEqual(doc_bad_perm.returncode, 0)
            checks_bad = {c["name"]: c for c in doc_bad_perm.json_stdout()["checks"]}
            self.assertEqual(checks_bad["auth_permissions"]["status"], "fail")
            os.chmod(auth_file, 0o600)

        # Stop the foreground serve process before install/uninstall --purge so Windows releases usage.db locks.
        proc.stop()

        # 4. `uninstall --purge` deletes auth/custom-<id>.json while `--dry-run --purge` preserves it.
        plugins_dir = env.root / "plugins"
        gemini_cfg = env.home_dir / ".gemini" / "config" / "config.json"
        gemini_cfg.parent.mkdir(parents=True, exist_ok=True)
        gemini_cfg.write_text('{"keep":"antigravity"}\n', encoding="utf-8")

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
            env=cli_env,
            timeout=30.0,
        )
        self.assertEqual(inst.returncode, 0, inst.stderr)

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
            env=cli_env,
            timeout=30.0,
        )
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertTrue(auth_file.is_file())

        purge = run_cli(
            [
                str(binary),
                "uninstall",
                "--plugins-dir",
                str(plugins_dir),
                "--purge",
                "--json",
            ],
            env=cli_env,
            timeout=30.0,
        )
        self.assertEqual(purge.returncode, 0, purge.stderr)
        self.assertFalse(auth_file.exists(), "uninstall --purge must delete auth/custom-purge-ep.json")
        self.assertFalse(auth_file.parent.exists(), "uninstall --purge must remove auth/ directory")
        self.assertFalse(cfg.exists(), "uninstall --purge must delete config.json")
        self.assertEqual(gemini_cfg.read_text(encoding="utf-8"), '{"keep":"antigravity"}\n')

    def test_cuj_custom_endpoints_dynamic_model_metadata_and_effort_submenus(self) -> None:
        """CUJ 5: /v1/models metadata drives groupedModels effort submenus, 1M context, clamped output tokens, vision, and verbatim reasoning_effort."""
        self.require_binary()
        env = self.make_env()

        upstream_key = "sk-custom-meta-e2e-key"
        upstream = self.start_mock_gemini()
        cloudcode_mock = self.start_mock_gemini()
        chat_calls: list[dict[str, Any]] = []
        chat_headers: list[dict[str, str]] = []

        def upstream_handler(req: CapturedRequest) -> Any:
            if req.path == "/v1/models":
                return JsonAction(
                    200,
                    {
                        "object": "list",
                        "data": [
                            {
                                "id": "deepseek-flash",
                                "name": "DeepSeek-V4.1-Flash",
                                "context_window": 1048576,
                                "max_output_tokens": 393216,
                                "input_modalities": ["text", "image"],
                                "effort": {
                                    "supported_levels": ["low", "high", "max"],
                                    "default_level": "high",
                                },
                            },
                            {
                                "id": "flat-model",
                                "name": "Flat-Model",
                                "context_window": 65536,
                                "input_modalities": ["text"],
                            },
                        ],
                    },
                )
            if req.path == "/v1/chat/completions":
                body = json.loads(req.body.decode("utf-8"))
                chat_calls.append(body)
                chat_headers.append(
                    {k.lower(): v for k, v in req.headers.items()}
                )
                return JsonAction(
                    200,
                    {
                        "id": "chatcmpl-meta-max",
                        "model": body["model"],
                        "choices": [
                            {
                                "index": 0,
                                "message": {"role": "assistant", "content": "ok-max"},
                                "finish_reason": "stop",
                            }
                        ],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14},
                    },
                )
            return JsonAction(404, {"error": {"message": "not found"}})

        upstream.set_handler(upstream_handler)
        cloudcode_mock.set_handler(
            lambda req: JsonAction(200, _sample_catalog())
            if req.path.endswith("fetchAvailableModels")
            else JsonAction(404, {"error": "not found"})
        )

        _cfg, proxy_port, sidecar_port, token, _proc = self._start_serve_with_sidecar(
            env,
            cloudcode_upstream_url=cloudcode_mock.base_url,
        )

        discovered = self._sidecar_post(
            sidecar_port,
            token,
            "discover_custom_models",
            {
                "id": "dsmeta",
                "base_url": f"{upstream.base_url}/v1",
                "api_key": {"set": upstream_key},
            },
        )
        self.assertTrue(discovered["supported"])
        by_id = {m["id"]: m for m in discovered["models"]}
        self.assertEqual(by_id["deepseek-flash"]["effort_levels"], ["low", "high", "max"])
        self.assertEqual(by_id["deepseek-flash"]["default_effort"], "high")
        self.assertEqual(by_id["deepseek-flash"]["max_output_tokens"], 393216)
        self.assertEqual(by_id["deepseek-flash"]["supports_images"], True)
        self.assertEqual(by_id["flat-model"]["supports_images"], False)
        self.assertNotIn("effort_levels", by_id["flat-model"])

        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {
                "id": "dsmeta",
                "name": "DS Meta",
                "base_url": f"{upstream.base_url}/v1",
                "enabled": True,
                "preset": "deepseek",
                "enabled_models": ["deepseek-flash", "flat-model"],
                "manual_models": [],
                "model_metadata": {
                    "deepseek-flash": {
                        "display_name": "DeepSeek-V4.1-Flash",
                        "context_window": 1048576,
                        "max_output_tokens": 393216,
                        "supports_images": True,
                        "effort_levels": ["low", "high", "max"],
                        "default_effort": "high",
                    },
                    "flat-model": {
                        "display_name": "Flat-Model",
                        "context_window": 65536,
                        "supports_images": False,
                    },
                },
                "api_key": {"set": upstream_key},
            },
        )

        self._poll_v1beta_models(
            proxy_port,
            expected_present={
                "models/custom--dsmeta--deepseek-flash",
                "models/custom--dsmeta--flat-model",
            },
        )

        catalog = self._fetch_catalog(proxy_port, "ya29.fake-e2e-token")
        models = catalog["models"]
        grouped = catalog["groupedModels"]

        base_id = "companion/custom--dsmeta--deepseek-flash"
        self.assertNotIn(base_id, models)
        self.assertIn(base_id, grouped)
        group = grouped[base_id]
        self.assertEqual(group["displayName"], "DeepSeek-V4.1-Flash (DS Meta)")
        self.assertEqual(group["defaultThinkingSuffix"], "high")
        self.assertEqual(
            [lvl["thinkingSuffix"] for lvl in group["supportedThinkingLevels"]],
            ["low", "high", "max"],
        )

        max_variant = models[f"{base_id}-max"]
        self.assertEqual(max_variant["maxTokens"], 1048576)
        self.assertEqual(max_variant["maxOutputTokens"], 128000)
        self.assertEqual(max_variant["supportsImages"], True)
        self.assertEqual(
            max_variant["modelUrl"],
            "gemini-api://custom--dsmeta--deepseek-flash~emax",
        )

        flat_id = "companion/custom--dsmeta--flat-model"
        self.assertIn(flat_id, models)
        self.assertNotIn(flat_id, grouped)
        self.assertEqual(models[flat_id]["maxTokens"], 65536)
        self.assertEqual(models[flat_id]["supportsImages"], False)

        resp = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/custom--dsmeta--deepseek-flash~emax:generateContent",
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}
            ).encode("utf-8"),
            timeout=10.0,
        )
        self.assertEqual(resp.status, 200, f"generateContent failed: {resp.text}")
        self.assertEqual(len(chat_calls), 1)
        self.assertEqual(chat_calls[0]["model"], "deepseek-flash")
        self.assertEqual(chat_calls[0]["reasoning_effort"], "max")
        self.assertTrue(
            chat_headers[0].get("x-session-id"),
            f"expected default x-session-id header, got {chat_headers[0]}",
        )
        self.assertNotIn("x-opencode-session", chat_headers[0])

        # Updating session_id_header to x-opencode-session hot-reloads and switches header name
        base_save_payload = {
            "id": "dsmeta",
            "name": "DS Meta",
            "base_url": f"{upstream.base_url}/v1",
            "enabled": True,
            "preset": "deepseek",
            "enabled_models": ["deepseek-flash", "flat-model"],
            "manual_models": [],
            "model_metadata": {
                "deepseek-flash": {
                    "display_name": "DeepSeek-V4.1-Flash",
                    "context_window": 1048576,
                    "max_output_tokens": 393216,
                    "supports_images": True,
                    "effort_levels": ["low", "high", "max"],
                    "default_effort": "high",
                },
                "flat-model": {
                    "display_name": "Flat-Model",
                    "context_window": 65536,
                    "supports_images": False,
                },
            },
        }
        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {**base_save_payload, "session_id_header": "x-opencode-session"},
        )
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            r = http_raw_request(
                "127.0.0.1",
                proxy_port,
                "POST",
                "/v1beta/models/custom--dsmeta--deepseek-flash~emax:generateContent",
                headers={"Content-Type": "application/json"},
                body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}).encode("utf-8"),
                timeout=10.0,
            )
            self.assertEqual(r.status, 200)
            if "x-opencode-session" in chat_headers[-1]:
                break
            time.sleep(0.05)
        self.assertIn("x-opencode-session", chat_headers[-1])
        self.assertNotIn("x-session-id", chat_headers[-1])

        # Updating session_id_header to "" disables sending any session header
        self._sidecar_post(
            sidecar_port,
            token,
            "save_custom_endpoint",
            {**base_save_payload, "session_id_header": ""},
        )
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            r = http_raw_request(
                "127.0.0.1",
                proxy_port,
                "POST",
                "/v1beta/models/custom--dsmeta--deepseek-flash~emax:generateContent",
                headers={"Content-Type": "application/json"},
                body=json.dumps({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}).encode("utf-8"),
                timeout=10.0,
            )
            self.assertEqual(r.status, 200)
            if "x-opencode-session" not in chat_headers[-1] and "x-session-id" not in chat_headers[-1]:
                break
            time.sleep(0.05)
        self.assertNotIn("x-opencode-session", chat_headers[-1])
        self.assertNotIn("x-session-id", chat_headers[-1])
