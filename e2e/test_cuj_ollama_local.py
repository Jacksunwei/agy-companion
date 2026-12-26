"""Local Ollama (`ollama-local`) provider end-to-end opaque-box CUJ (`--suite cuj`).

Exercises the real compiled `agy-companion` binary (proxy, Sidecar Web UI,
`models`, and `doctor`) against hermetic loopback mock Local Ollama and mock
CloudCode servers:
1. Sidecar `/_api/save_settings` enables `providers.ollama_local` with zero auth
   files written, `/_api/test_connection` (`{"provider": "ollama_local"}`), and
   `/_api/get_ollama_local_models` live `/api/tags` + `/api/show` discovery with
   embedding exclusion and zero `Authorization` headers.
2. Streaming `/v1beta/models/olocal--qwen3~c8b:streamGenerateContent?alt=sse`
   forwards `options.num_ctx`, keeps zero `Authorization` headers, translates
   NDJSON back to Gemini SSE, and attributes `provider="ollama-local"` and bare
   `model="qwen3:8b"` in `usage.db`.
3. `fetchAvailableModels` injects enabled local models into disjoint
   `MODEL_PLACEHOLDER_M900..=M999` slots with `(Ollama Local)` picker suffix,
   `GET /v1beta/models` lists `models/olocal--...`, `models --json` emits
   canonical `olocal--` URLs (including HuggingFace `/` + `:` tags), and
   `doctor --json` passes with Local Ollama only (no cloud API keys).
"""

from __future__ import annotations

import json
import time
from typing import Any

from harness import (
    E2ETestCase,
    find_free_port,
    http_raw_request,
    http_stream_request,
    poll_usage_events,
    run_cli,
)
from mock_gemini import (
    CapturedRequest,
    JsonAction,
    NdjsonStreamAction,
    build_ndjson_bytes,
)


def _sample_cloudcode_catalog() -> dict[str, Any]:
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


class TestCujOllamaLocal(E2ETestCase):
    SUITE = "cuj"
    FEATURE = "OLLAMA_LOCAL"

    def test_cuj_ollama_local_discovery_streaming_usage_catalog_and_cli(self) -> None:
        """Keyless Local Ollama discovery, streaming chat with num_ctx, M900+ catalog injection, usage attribution, models & doctor."""
        binary = self.require_binary()
        env = self.make_env()

        local_ollama = self.start_mock_gemini()
        cloudcode_mock = self.start_mock_gemini()
        chat_requests: list[dict[str, Any]] = []
        auth_violations: list[str] = []

        hf_tag = "hf.co/unsloth/Qwen3-8B-GGUF:Q4_K_M"

        def local_ollama_handler(req: CapturedRequest) -> Any:
            if (
                req.header("authorization") is not None
                or req.header("x-goog-api-key") is not None
                or "key" in req.query_params
            ):
                auth_violations.append(f"{req.method} {req.path}")
                return JsonAction(400, {"error": "local ollama must be keyless"})

            if req.path == "/api/tags":
                return JsonAction(
                    200,
                    {
                        "models": [
                            {
                                "name": "qwen3:8b",
                                "size": 5_225_388_164,
                                "details": {
                                    "family": "qwen3",
                                    "parameter_size": "8.2B",
                                    "quantization_level": "Q4_K_M",
                                },
                            },
                            {
                                "name": hf_tag,
                                "size": 5_000_000_000,
                                "details": {
                                    "family": "qwen3",
                                    "parameter_size": "8.2B",
                                    "quantization_level": "Q4_K_M",
                                },
                            },
                            {
                                "name": "nomic-embed-text:latest",
                                "size": 274_000_000,
                            },
                        ]
                    },
                )

            if req.path == "/api/show":
                payload = json.loads(req.body.decode("utf-8"))
                model_name = payload.get("model")
                if model_name == "qwen3:8b":
                    return JsonAction(
                        200,
                        {
                            "capabilities": ["completion", "tools", "thinking"],
                            "thinking": True,
                            "model_info": {"qwen3.context_length": 40960},
                        },
                    )
                if model_name == hf_tag:
                    return JsonAction(
                        200,
                        {
                            "capabilities": ["completion", "tools"],
                            "model_info": {"qwen3.context_length": 32768},
                        },
                    )
                return JsonAction(200, {"capabilities": ["embedding"]})

            if req.path == "/api/chat":
                payload = json.loads(req.body.decode("utf-8"))
                chat_requests.append(payload)
                return NdjsonStreamAction(
                    status=200,
                    chunks=[
                        build_ndjson_bytes(
                            [
                                {
                                    "model": payload["model"],
                                    "message": {
                                        "role": "assistant",
                                        "content": "",
                                        "thinking": "Checking local model.",
                                    },
                                    "done": False,
                                },
                                {
                                    "model": payload["model"],
                                    "message": {
                                        "role": "assistant",
                                        "content": "Hello from local Ollama!",
                                    },
                                    "done": False,
                                },
                                {
                                    "model": payload["model"],
                                    "message": {"role": "assistant", "content": ""},
                                    "done": True,
                                    "done_reason": "stop",
                                    "prompt_eval_count": 42,
                                    "eval_count": 17,
                                },
                            ]
                        )
                    ],
                )

            return JsonAction(404, {"error": f"unexpected local path {req.path}"})

        def cloudcode_handler(req: CapturedRequest) -> Any:
            if req.path == "/v1internal:fetchAvailableModels":
                return JsonAction(200, _sample_cloudcode_catalog())
            return JsonAction(404, {"error": f"unexpected cloudcode path {req.path}"})

        local_ollama.set_handler(local_ollama_handler)
        cloudcode_mock.set_handler(cloudcode_handler)

        proxy_port = find_free_port()
        cfg = env.write_config(
            env.make_config_dict(
                listen_port=proxy_port,
                cloudcode_upstream_url=cloudcode_mock.base_url,
            )
        )

        # 1. Configure Local Ollama via Sidecar Web UI API (keyless, zero auth files).
        ui = self.start_sidecar_ui(env, config_path=cfg)
        snap0 = ui.call_tool("get_settings", {})["structuredContent"]
        self.assertIsNone(snap0["config"]["providers"].get("ollama_local"))

        saved = ui.call_tool(
            "save_settings",
            {
                "providers": {
                    "ollama_local": {
                        "enabled": True,
                        "base_url": local_ollama.base_url,
                        "enabled_models": ["qwen3:8b", hf_tag],
                        "num_ctx": 16384,
                    }
                }
            },
        )["structuredContent"]
        ol_cfg = saved["config"]["providers"]["ollama_local"]
        self.assertIs(ol_cfg["enabled"], True)
        self.assertEqual(ol_cfg["base_url"], local_ollama.base_url)
        self.assertEqual(ol_cfg["enabled_models"], ["qwen3:8b", hf_tag])
        self.assertEqual(ol_cfg["num_ctx"], 16384)
        self.assertFalse((env.config_dir / "auth" / "ollama-local.json").exists())

        test_res = ui.call_tool(
            "test_connection", {"provider": "ollama_local"}
        )["structuredContent"]
        self.assertIs(test_res["ok"], True, test_res)
        self.assertIn("2 models", test_res["message"])

        disc = ui.call_tool(
            "get_ollama_local_models", {"force_refresh": True}
        )["structuredContent"]
        self.assertIs(disc["reachable"], True, disc)
        self.assertIs(disc["cached"], False)
        disc_ids = [m["id"] for m in disc["models"]]
        self.assertEqual(disc_ids, ["qwen3:8b", hf_tag])
        self.assertNotIn("nomic-embed-text:latest", disc_ids)

        # 2. Verify hot-reloaded proxy serves /v1beta/models, streaming chat, usage.db, and M900+ catalog.
        deadline = time.monotonic() + 10.0
        while True:
            try:
                health = http_raw_request("127.0.0.1", proxy_port, "GET", "/health")
                if health.status == 200:
                    break
            except OSError:
                pass
            if time.monotonic() >= deadline:
                self.fail(f"proxy on port {proxy_port} did not become healthy within 10s")
            time.sleep(0.05)

        v1_models = http_raw_request("127.0.0.1", proxy_port, "GET", "/v1beta/models")
        self.assertEqual(v1_models.status, 200, v1_models.text)
        v1_names = {m["name"] for m in v1_models.json().get("models", [])}
        self.assertIn("models/olocal--qwen3~c8b", v1_names)
        self.assertIn("models/olocal--hf.co~sunsloth~sQwen3-8B-GGUF~cQ4_K_M", v1_names)

        sse_chunks: list[bytes] = []
        with http_stream_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1beta/models/olocal--qwen3~c8b:streamGenerateContent?alt=sse",
            body=json.dumps(
                {"contents": [{"role": "user", "parts": [{"text": "Say hi"}]}]}
            ).encode("utf-8"),
            headers={"Content-Type": "application/json"},
        ) as stream_resp:
            self.assertEqual(stream_resp.status, 200)
            for chunk, _ts in stream_resp.iter_chunks():
                sse_chunks.append(chunk)
        sse_text = b"".join(sse_chunks).decode("utf-8", errors="replace")
        frames = _parse_sse_json_frames(sse_text)
        combined_text = "".join(
            part.get("text", "")
            for frame in frames
            for cand in frame.get("candidates", [])
            for part in cand.get("content", {}).get("parts", [])
            if not part.get("thought")
        )
        self.assertIn("Hello from local Ollama!", combined_text)
        self.assertEqual(len(chat_requests), 1)
        self.assertEqual(chat_requests[0]["model"], "qwen3:8b")
        self.assertEqual(chat_requests[0].get("options", {}).get("num_ctx"), 16384)
        self.assertEqual(auth_violations, [], f"unexpected auth headers sent: {auth_violations}")

        _files, events = poll_usage_events(env.usage_dir, min_count=1, timeout=5.0, interval=0.02)
        local_events = [e for e in events if e["provider"] == "ollama-local"]
        self.assertEqual(len(local_events), 1, events)
        self.assertEqual(local_events[0]["model"], "qwen3:8b")
        self.assertEqual(local_events[0]["input_tokens"], 42)
        self.assertEqual(local_events[0]["output_tokens"], 17)

        cat_resp = http_raw_request(
            "127.0.0.1",
            proxy_port,
            "POST",
            "/v1internal:fetchAvailableModels",
            body=b"{}",
            headers={"Content-Type": "application/json"},
        )
        self.assertEqual(cat_resp.status, 200, cat_resp.text)
        cat = cat_resp.json()
        models_map = cat["models"]
        local_entries = {
            k: v
            for k, v in models_map.items()
            if k.startswith("companion/olocal--")
        }
        self.assertGreaterEqual(len(local_entries), 2, local_entries)
        valid_m900_band = {f"MODEL_PLACEHOLDER_M{i}" for i in range(900, 1000)}
        for key, detail in local_entries.items():
            self.assertIn(detail["model"], valid_m900_band, f"{key} must use M900..=M999")
            self.assertIn("(Ollama Local)", detail["displayName"])

        # 3. CLI `models --json` and `doctor --json` pass cleanly with Local Ollama only.
        cli_env = env.build_env()
        models_cli = run_cli(
            [str(binary), "models", "--json", "--config", str(cfg), "--port", str(proxy_port)],
            env=cli_env,
        )
        self.assertEqual(models_cli.returncode, 0, models_cli.stderr)
        custom_urls = {
            item["modelName"]
            for item in models_cli.json_stdout()["customModelsConfig"]["customModels"]
        }
        self.assertIn(
            f"gemini-api://http://127.0.0.1:{proxy_port}/models/olocal--qwen3~c8b",
            custom_urls,
        )
        self.assertIn(
            f"gemini-api://http://127.0.0.1:{proxy_port}/models/olocal--hf.co~sunsloth~sQwen3-8B-GGUF~cQ4_K_M",
            custom_urls,
        )

        doctor_cli = run_cli(
            [str(binary), "doctor", "--json", "--config", str(cfg)],
            env=cli_env,
        )
        self.assertEqual(doctor_cli.returncode, 0, doctor_cli.stderr)
        doc = doctor_cli.json_stdout()
        self.assertIs(doc["ok"], True, doc)
        checks_by_name = {c["name"]: c for c in doc["checks"]}
        self.assertEqual(checks_by_name["provider_auth"]["status"], "pass")
        self.assertIn("Ollama Local", checks_by_name["provider_auth"]["message"])
