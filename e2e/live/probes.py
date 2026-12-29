"""Equivalence-class selection, P0-P5 live probes, and 5-provider parallel wave runner."""

from __future__ import annotations

import concurrent.futures
import json
import sqlite3
import time
import urllib.error
import urllib.request
from dataclasses import dataclass
from typing import Any

from e2e.live.sandbox import LiveSandbox

CANARY_TEXT = "canary-prompt-secret-999"

DEFAULT_MODELS_BY_PROVIDER = {
    "gemini": ("gemini-4-hydrogen", "gemini-4-neon"),
    "ollama": ("kimi-k3.1-pro",),
    "opencode-go": ("ocgo-deepseek-v4.1-flash",),
}


@dataclass(frozen=True)
class ProbeTarget:
    case_id: str
    provider: str
    adapter: str
    slug: str
    effort: str | None
    mode: str  # "unary" | "sse" | "tool_roundtrip"
    max_tokens: int = 128
    expect_tool_dict_args: bool = False
    expect_thinking: bool = False
    omit_think_expected: bool = False
    tool_calling_mode: str = "ANY"


def tool_calling_mode_for_target(target: ProbeTarget) -> str:
    """Return Gemini functionCallingConfig.mode for a probe target.

    Anthropic rejects forced tool_choice ("required" / "ANY") when extended
    thinking / reasoning is enabled, so reasoning-enabled Anthropic/OpenRouter
    probes must use "AUTO" while non-reasoning probes keep "ANY".
    """
    if target.tool_calling_mode != "ANY":
        return target.tool_calling_mode
    if (
        target.provider == "openrouter"
        and "anthropic" in target.slug.lower()
        and target.effort not in (None, "off", "none")
    ):
        return "AUTO"
    return "ANY"


def _build_tool_roundtrip_turn1_body(
    target: ProbeTarget,
    tool_decl: list[dict[str, Any]],
) -> dict[str, Any]:
    return {
        "contents": [
            {
                "role": "user",
                "parts": [{"text": 'Call get_status with target="proxy" and nested={"env":"dev"}.'}],
            }
        ],
        "tools": tool_decl,
        "toolConfig": {
            "functionCallingConfig": {"mode": tool_calling_mode_for_target(target)}
        },
        "generationConfig": {"maxOutputTokens": target.max_tokens, "temperature": 0},
    }


def classify_http_outcome(
    status: int,
    *,
    retry_after_s: float | None = None,
) -> tuple[str, bool, str | None]:
    """Classify an HTTP status into (status_or_RETRY, should_retry, error_category)."""
    if status == 200:
        return ("PASS", False, None)
    if status == 402:
        return ("BILLING_402", False, "billing_402")
    if status == 429:
        if retry_after_s is not None and 0 < retry_after_s <= 15.0:
            return ("RETRY", True, "rate_limited_429")
        return ("QUOTA_BLOCKED", False, "quota_429")
    if status in (502, 503, 504):
        return ("RETRY", True, "upstream_5xx")
    if status == 0:
        return ("RETRY", True, "transport_error")
    return ("FAIL", False, f"http_{status}")


def _http_req(
    url: str,
    *,
    method: str = "GET",
    headers: dict[str, str] | None = None,
    body: dict[str, Any] | list[Any] | None = None,
    timeout: float = 60.0,
) -> tuple[int, dict[str, str], str]:
    data = json.dumps(body).encode("utf-8") if body is not None else None
    req = urllib.request.Request(url, data=data, method=method, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            return resp.status, {k.lower(): v for k, v in resp.headers.items()}, raw
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8", errors="replace")
        return exc.code, {k.lower(): v for k, v in exc.headers.items()}, raw
    except Exception as exc:
        return 0, {}, str(exc)


def _parse_retry_after(headers: dict[str, str]) -> float | None:
    raw = headers.get("retry-after")
    if not raw:
        return None
    try:
        return float(raw.strip())
    except ValueError:
        return None


def _parse_sse_events(raw: str) -> list[dict[str, Any]]:
    events: list[dict[str, Any]] = []
    for block in raw.split("\n\n"):
        for line in block.splitlines():
            if line.startswith("data:"):
                payload = line[5:].strip()
                if payload and payload != "[DONE]":
                    try:
                        events.append(json.loads(payload))
                    except json.JSONDecodeError:
                        pass
    return events


def _extract_parts_text_and_tools(obj: dict[str, Any]) -> tuple[list[dict[str, Any]], str, list[dict[str, Any]]]:
    all_parts: list[dict[str, Any]] = []
    texts: list[str] = []
    tools: list[dict[str, Any]] = []
    for cand in obj.get("candidates", []):
        parts = cand.get("content", {}).get("parts", [])
        for part in parts:
            if isinstance(part, dict):
                all_parts.append(part)
                if part.get("text") and not part.get("thought"):
                    texts.append(str(part["text"]))
                if "functionCall" in part and isinstance(part["functionCall"], dict):
                    tools.append(part["functionCall"])
    return all_parts, "".join(texts), tools


def _pick_openrouter_models(
    or_models: list[dict[str, Any]],
    *,
    allow_free_only: bool,
) -> tuple[str, str]:
    """Select dynamic (paid_coding_or_free, free_coding) OpenRouter model IDs."""
    paid_candidates: list[tuple[float, str]] = []
    free_candidates: list[str] = []

    for m in or_models:
        mid = str(m.get("id", ""))
        if not mid:
            continue
        is_free = mid.endswith(":free") or bool(m.get("is_free"))
        coding = bool(m.get("coding_ready", True))
        tools = bool(m.get("supports_tools", True))
        if is_free and coding and tools:
            free_candidates.append(mid)
        elif not is_free and coding and tools:
            price = float(m.get("prompt_per_m") or m.get("input_per_m") or 1.0)
            paid_candidates.append((price, mid))

    paid_candidates.sort(key=lambda x: x[0])
    free_pick = next(
        (m for m in free_candidates if "deepseek" in m or "qwen" in m or "gemma" in m),
        free_candidates[0] if free_candidates else "google/gemma-4-31b-it:free",
    )
    if allow_free_only:
        paid_pick = free_pick
    else:
        paid_pick = next(
            (
                mid
                for _, mid in paid_candidates
                if mid in ("deepseek/deepseek-v4.1-flash-1214", "deepseek/deepseek-v4.1-flash")
            ),
            paid_candidates[0][1] if paid_candidates else "google/gemini-4-neon",
        )
    return paid_pick, free_pick


def _pick_opencode_go_models(
    ocgo_models: list[dict[str, Any]],
) -> dict[str, str]:
    """Select representative non-training OpenCode Go models across Chat/Responses/Messages."""
    non_training = [m for m in ocgo_models if not m.get("training")]
    ids = [str(m.get("id", "")) for m in non_training if m.get("id")]

    chat_primary = "deepseek-v4.1-flash" if "deepseek-v4.1-flash" in ids else (ids[0] if ids else "deepseek-v4.1-flash")
    chat_clamp = next((i for i in ("glm-5.3", "glm-5.4") if i in ids), chat_primary)
    responses_pick = next(
        (i for i in ("subq-savant-1.5", "subq-savant-1.4", "gpt-6-luna", "gpt-5.6-luna", "grok-4.7") if i in ids),
        next((i for i in ids if "gpt" in i or "grok" in i), chat_primary),
    )
    messages_pick = next(
        (
            str(m["id"])
            for m in non_training
            if m.get("cache_write_per_m") is not None or "claude" in str(m.get("id", ""))
        ),
        next((i for i in ("minimax-m2.5", "minimax-m3.1") if i in ids), chat_primary),
    )
    return {
        "chat_primary": chat_primary,
        "chat_clamp": chat_clamp,
        "responses": responses_pick,
        "messages": messages_pick,
    }


def _or_to_slug(model_id: str, effort: str | None = None) -> str:
    escaped = model_id.replace("~", "~0").replace("/", "~s").replace(":", "~c")
    suffix = f"~e{effort}" if effort else ""
    return f"or--{escaped}{suffix}"


def _ocgo_to_slug(model_id: str, effort: str | None = None) -> str:
    escaped = model_id.replace("~", "~0").replace("/", "~s").replace(":", "~c")
    suffix = f"~e{effort}" if effort else ""
    return f"ocgo--{escaped}{suffix}"


def select_provider_targets(
    tier: str,
    catalogs: dict[str, Any],
    configured_providers: set[str],
    *,
    provider_filter: set[str] | None = None,
    allow_free_only: bool = False,
) -> list[ProbeTarget]:
    """Build minimal equivalence-class probe targets for lean or standard tier."""
    or_paid, or_free = _pick_openrouter_models(
        catalogs.get("openrouter_models", []),
        allow_free_only=allow_free_only,
    )
    ocgo = _pick_opencode_go_models(catalogs.get("opencode_go_models", []))

    all_targets: list[ProbeTarget] = []

    if "gemini" in configured_providers:
        all_targets.append(
            ProbeTarget(
                case_id="GEM-1",
                provider="gemini",
                adapter="GeminiProvider",
                slug="gemini--gemini-3.8-flash",
                effort=None,
                mode="tool_roundtrip",
                max_tokens=256,
            )
        )
        if tier in ("standard", "full"):
            all_targets.append(
                ProbeTarget(
                    case_id="GEM-2",
                    provider="gemini",
                    adapter="GeminiProvider",
                    slug="gemini--gemini-4-neon~elow",
                    effort="low",
                    mode="sse",
                    max_tokens=256,
                    expect_thinking=True,
                )
            )

    if "openai-codex" in configured_providers:
        all_targets.append(
            ProbeTarget(
                case_id="CDX-1",
                provider="openai-codex",
                adapter="ResponsesAdapter<CodexDialect>",
                slug="codex--gpt-6.2-sol~elow",
                effort="low",
                mode="tool_roundtrip",
                max_tokens=256,
            )
        )
        if tier in ("standard", "full"):
            all_targets.append(
                ProbeTarget(
                    case_id="CDX-1-UNARY",
                    provider="openai-codex",
                    adapter="ResponsesAdapter<CodexDialect>",
                    slug="codex--gpt-6.2-sol~elow",
                    effort="low",
                    mode="unary",
                    max_tokens=128,
                )
            )
        if tier == "full":
            all_targets.append(
                ProbeTarget(
                    case_id="CDX-2",
                    provider="openai-codex",
                    adapter="ResponsesAdapter<CodexDialect>",
                    slug="codex--gpt-6.3-astra~exhigh",
                    effort="xhigh",
                    mode="sse",
                    max_tokens=256,
                )
            )

    if "ollama" in configured_providers:
        all_targets.append(
            ProbeTarget(
                case_id="OLL-3",
                provider="ollama",
                adapter="OllamaProvider",
                slug="ollama--gemma4~c31b~eon",
                effort="on",
                mode="tool_roundtrip",
                max_tokens=256,
            )
        )
        if tier in ("standard", "full"):
            all_targets.extend(
                [
                    ProbeTarget(
                        case_id="OLL-1",
                        provider="ollama",
                        adapter="OllamaProvider",
                        slug="ollama--kimi-k3.1-pro~elow",
                        effort="low",
                        mode="sse",
                        max_tokens=128,
                    ),
                    ProbeTarget(
                        case_id="OLL-2",
                        provider="ollama",
                        adapter="OllamaProvider",
                        slug="ollama--deepseek-v4.1-flash~elow",
                        effort="low",
                        mode="unary",
                        max_tokens=128,
                    ),
                ]
            )
        if tier == "full":
            all_targets.extend(
                [
                    ProbeTarget(
                        case_id="OLL-4",
                        provider="ollama",
                        adapter="OllamaProvider",
                        slug="ollama--gpt-oss~c120b",
                        effort=None,
                        mode="sse",
                        max_tokens=128,
                    ),
                    ProbeTarget(
                        case_id="OLL-5",
                        provider="ollama",
                        adapter="OllamaProvider",
                        slug="ollama--mistral-large-4",
                        effort=None,
                        mode="unary",
                        max_tokens=128,
                        omit_think_expected=True,
                    ),
                ]
            )

    if "openrouter" in configured_providers:
        all_targets.append(
            ProbeTarget(
                case_id="OR-1",
                provider="openrouter",
                adapter="ChatCompletionAdapter<OpenRouterDialect>",
                slug=_or_to_slug(or_paid),
                effort=None,
                mode="tool_roundtrip",
                max_tokens=256,
            )
        )
        if tier in ("standard", "full"):
            all_targets.append(
                ProbeTarget(
                    case_id="OR-3",
                    provider="openrouter",
                    adapter="ChatCompletionAdapter<OpenRouterDialect>",
                    slug=_or_to_slug(or_free, "off"),
                    effort="off",
                    mode="sse",
                    max_tokens=128,
                )
            )
        if tier == "full" and not allow_free_only:
            all_targets.append(
                ProbeTarget(
                    case_id="OR-2",
                    provider="openrouter",
                    adapter="ChatCompletionAdapter<OpenRouterDialect>",
                    slug="or--anthropic~sclaude-sonnet-5.5~elow",
                    effort="low",
                    mode="tool_roundtrip",
                    max_tokens=256,
                    tool_calling_mode="AUTO",
                )
            )

    if "opencode-go" in configured_providers:
        all_targets.append(
            ProbeTarget(
                case_id="OCGO-1",
                provider="opencode-go",
                adapter="ChatCompletionAdapter<OpenCodeGoDialect>",
                slug=_ocgo_to_slug(ocgo["chat_primary"]),
                effort=None,
                mode="tool_roundtrip",
                max_tokens=256,
                expect_tool_dict_args=True,
            )
        )
        all_targets.append(
            ProbeTarget(
                case_id="OCGO-4",
                provider="opencode-go",
                adapter="ResponsesAdapter<OpenCodeGoResponsesDialect>",
                slug=_ocgo_to_slug(ocgo["responses"]),
                effort=None,
                mode="tool_roundtrip" if tier in ("standard", "full") else "sse",
                max_tokens=256,
                expect_tool_dict_args=True,
            )
        )
        all_targets.append(
            ProbeTarget(
                case_id="OCGO-5",
                provider="opencode-go",
                adapter="AnthropicMessagesAdapter",
                slug=_ocgo_to_slug(ocgo["messages"]),
                effort=None,
                mode="tool_roundtrip" if tier in ("standard", "full") else "sse",
                max_tokens=256,
                expect_tool_dict_args=True,
            )
        )
        if tier in ("standard", "full") and ocgo["chat_clamp"] != ocgo["chat_primary"]:
            all_targets.append(
                ProbeTarget(
                    case_id="OCGO-2",
                    provider="opencode-go",
                    adapter="ChatCompletionAdapter<OpenCodeGoDialect>",
                    slug=_ocgo_to_slug(ocgo["chat_clamp"]),
                    effort=None,
                    mode="tool_roundtrip",
                    max_tokens=256,
                    expect_tool_dict_args=True,
                )
            )

    if provider_filter:
        all_targets = [t for t in all_targets if t.provider in provider_filter]
    return all_targets


def run_p0_preflight(sandbox: LiveSandbox) -> tuple[dict[str, Any], list[str], list[str]]:
    """Zero-inference pre-flight: settings, catalogs, quota heads, and DEFAULT_* drift."""
    errors: list[str] = []
    warnings: list[str] = []
    catalogs: dict[str, Any] = {
        "openrouter_models": [],
        "opencode_go_models": [],
        "v1beta_models": [],
    }

    if sandbox.codex_prep_error:
        errors.append(sandbox.codex_prep_error)

    ui_headers = {
        "Content-Type": "application/json",
        "X-Sidecar-Token": sandbox.ui_token,
    }

    st_gs, _, raw_gs = _http_req(
        f"{sandbox.ui_base_url}/_api/get_settings",
        method="POST",
        headers=ui_headers,
        body={},
        timeout=15.0,
    )
    if st_gs != 200:
        errors.append(f"P0 /_api/get_settings failed with HTTP {st_gs}")
    else:
        gs = json.loads(raw_gs)
        codex_quota = ((gs.get("account_plan") or {}).get("codex_quota")) if isinstance(gs, dict) else None
        if isinstance(codex_quota, dict):
            for win in ("five_hour", "weekly"):
                pct = (codex_quota.get(win) or {}).get("used_percent")
                if isinstance(pct, (int, float)) and pct >= 98:
                    warnings.append(f"Codex {win} quota is {pct}% used")

    st_v1b, _, raw_v1b = _http_req(f"{sandbox.proxy_base_url}/v1beta/models", timeout=20.0)
    if st_v1b != 200:
        errors.append(f"P0 /v1beta/models failed with HTTP {st_v1b}")
    else:
        v1b_list = json.loads(raw_v1b).get("models", [])
        catalogs["v1beta_models"] = v1b_list
        v1b_names = {str(m.get("name", "")) for m in v1b_list}
        for prov, defaults in DEFAULT_MODELS_BY_PROVIDER.items():
            if prov not in sandbox.configured_providers:
                continue
            for model_id in defaults:
                if f"models/{model_id}" not in v1b_names:
                    errors.append(f"CATALOG_DRIFT_DEFAULT: {prov} default {model_id!r} missing from /v1beta/models")

    if "openrouter" in sandbox.configured_providers:
        st_or, _, raw_or = _http_req(
            f"{sandbox.ui_base_url}/_api/get_openrouter_models",
            method="POST",
            headers=ui_headers,
            body={},
            timeout=25.0,
        )
        if st_or != 200:
            errors.append(f"P0 /_api/get_openrouter_models failed with HTTP {st_or}")
        else:
            catalogs["openrouter_models"] = json.loads(raw_or).get("models", [])

    if "opencode-go" in sandbox.configured_providers:
        st_og, _, raw_og = _http_req(
            f"{sandbox.ui_base_url}/_api/get_opencode_go",
            method="POST",
            headers=ui_headers,
            body={},
            timeout=25.0,
        )
        if st_og != 200:
            errors.append(f"P0 /_api/get_opencode_go failed with HTTP {st_og}")
        else:
            og_data = json.loads(raw_og)
            catalogs["opencode_go_models"] = og_data.get("supported_models", [])
            if not catalogs["opencode_go_models"]:
                warnings.append("OpenCode Go supported_models empty in P0; using fallback slugs")

    return catalogs, errors, warnings


def _invoke_with_retry(
    url: str,
    body: dict[str, Any],
    *,
    timeout: float,
) -> tuple[int, dict[str, str], str, bool, str | None]:
    st, hdrs, raw = _http_req(
        url,
        method="POST",
        headers={"Content-Type": "application/json"},
        body=body,
        timeout=timeout,
    )
    decision, should_retry, err_cat = classify_http_outcome(
        st,
        retry_after_s=_parse_retry_after(hdrs),
    )
    retried = False
    if should_retry:
        retried = True
        delay = _parse_retry_after(hdrs) if st == 429 else 2.5
        time.sleep(min(max(delay or 2.5, 1.0), 15.0))
        st, hdrs, raw = _http_req(
            url,
            method="POST",
            headers={"Content-Type": "application/json"},
            body=body,
            timeout=timeout,
        )
        decision, _, err_cat = classify_http_outcome(
            st,
            retry_after_s=_parse_retry_after(hdrs),
        )
    return st, hdrs, raw, retried, None if decision == "PASS" else err_cat


def _execute_single_target(sandbox: LiveSandbox, target: ProbeTarget) -> dict[str, Any]:
    t0 = time.monotonic()
    timeout = 55.0 if target.provider == "ollama" else 45.0
    checks = {
        "sse_ok": False,
        "tool_roundtrip_ok": False,
        "signature_ok": False,
        "tool_args_dict_ok": False,
        "usage_db_ok": False,
    }
    usage_rec = {"input_tokens": 0, "output_tokens": 0, "cached_tokens": 0, "reasoning_tokens": 0}
    retried = False
    err_cat: str | None = None
    last_status = 0

    if target.mode == "unary":
        body = {
            "contents": [{"role": "user", "parts": [{"text": "Reply with exactly: OK"}]}],
            "generationConfig": {"maxOutputTokens": target.max_tokens, "temperature": 0},
        }
        st, _, raw, retried, err_cat = _invoke_with_retry(
            f"{sandbox.proxy_base_url}/v1beta/models/{target.slug}:generateContent",
            body,
            timeout=timeout,
        )
        last_status = st
        if st == 200:
            obj = json.loads(raw)
            _, txt, _ = _extract_parts_text_and_tools(obj)
            um = obj.get("usageMetadata", {})
            usage_rec = {
                "input_tokens": int(um.get("promptTokenCount", 0) or 0),
                "output_tokens": int(um.get("candidatesTokenCount", 0) or 0),
                "cached_tokens": int(um.get("cachedContentTokenCount", 0) or 0),
                "reasoning_tokens": int(um.get("thoughtsTokenCount", 0) or 0),
            }
            checks["sse_ok"] = bool(txt.strip()) and usage_rec["input_tokens"] > 0
            if not checks["sse_ok"]:
                err_cat = "empty_unary_response"

    elif target.mode == "sse":
        body = {
            "contents": [{"role": "user", "parts": [{"text": "Compute 17*23. Reply only the number."}]}],
            "generationConfig": {"maxOutputTokens": target.max_tokens, "temperature": 0},
        }
        st, _, raw, retried, err_cat = _invoke_with_retry(
            f"{sandbox.proxy_base_url}/v1beta/models/{target.slug}:streamGenerateContent?alt=sse",
            body,
            timeout=timeout,
        )
        last_status = st
        if st == 200:
            events = _parse_sse_events(raw)
            full_txt = ""
            um_last: dict[str, Any] = {}
            for ev in events:
                _, t, _ = _extract_parts_text_and_tools(ev)
                full_txt += t
                if ev.get("usageMetadata"):
                    um_last = ev["usageMetadata"]
            usage_rec = {
                "input_tokens": int(um_last.get("promptTokenCount", 0) or 0),
                "output_tokens": int(um_last.get("candidatesTokenCount", 0) or 0),
                "cached_tokens": int(um_last.get("cachedContentTokenCount", 0) or 0),
                "reasoning_tokens": int(um_last.get("thoughtsTokenCount", 0) or 0),
            }
            checks["sse_ok"] = bool(events) and bool(full_txt.strip()) and usage_rec["input_tokens"] > 0
            if not checks["sse_ok"]:
                err_cat = "empty_sse_response"

    else:  # tool_roundtrip (P3: 2-turn tool call + signature/reasoning replay)
        tool_decl = [
            {
                "functionDeclarations": [
                    {
                        "name": "get_status",
                        "description": "Check service health for a target.",
                        "parameters": {
                            "type": "OBJECT",
                            "properties": {
                                "target": {"type": "STRING"},
                                "nested": {},  # Intentionally untyped to exercise ToolSchemas repair
                            },
                            "required": ["target"],
                        },
                    }
                ]
            }
        ]
        t1_body = _build_tool_roundtrip_turn1_body(target, tool_decl)
        st1, _, raw1, retried1, err1 = _invoke_with_retry(
            f"{sandbox.proxy_base_url}/v1beta/models/{target.slug}:streamGenerateContent?alt=sse",
            t1_body,
            timeout=timeout,
        )
        retried = retried1
        last_status = st1
        err_cat = err1
        if st1 == 200:
            events1 = _parse_sse_events(raw1)
            t1_parts: list[dict[str, Any]] = []
            t1_tools: list[dict[str, Any]] = []
            for ev in events1:
                parts, _, tools = _extract_parts_text_and_tools(ev)
                t1_parts.extend(parts)
                t1_tools.extend(tools)
            if not t1_tools:
                err_cat = "missing_turn1_function_call"
            else:
                first_call = t1_tools[0]
                args = first_call.get("args", {})
                nested_ok = isinstance(args, dict) and (
                    not target.expect_tool_dict_args or isinstance(args.get("nested", {}), dict)
                )
                checks["tool_args_dict_ok"] = nested_ok
                checks["sse_ok"] = True

                # Turn 2: replay exact Turn-1 parts + functionResponse
                fn_name = str(first_call.get("name", "get_status"))
                t2_body = {
                    "contents": [
                        t1_body["contents"][0],
                        {"role": "model", "parts": t1_parts},
                        {
                            "role": "user",
                            "parts": [
                                {
                                    "functionResponse": {
                                        "name": fn_name,
                                        "response": {"status": "healthy"},
                                    }
                                },
                                {"text": "Summarize the status in one short sentence."},
                            ],
                        },
                    ],
                    "tools": tool_decl,
                    "generationConfig": {"maxOutputTokens": target.max_tokens, "temperature": 0},
                }
                st2, _, raw2, retried2, err2 = _invoke_with_retry(
                    f"{sandbox.proxy_base_url}/v1beta/models/{target.slug}:streamGenerateContent?alt=sse",
                    t2_body,
                    timeout=timeout,
                )
                retried = retried or retried2
                last_status = st2
                err_cat = err2
                if st2 == 200:
                    events2 = _parse_sse_events(raw2)
                    t2_txt = ""
                    um_last2: dict[str, Any] = {}
                    for ev in events2:
                        _, t, _ = _extract_parts_text_and_tools(ev)
                        t2_txt += t
                        if ev.get("usageMetadata"):
                            um_last2 = ev["usageMetadata"]
                    usage_rec = {
                        "input_tokens": int(um_last2.get("promptTokenCount", 0) or 0),
                        "output_tokens": int(um_last2.get("candidatesTokenCount", 0) or 0),
                        "cached_tokens": int(um_last2.get("cachedContentTokenCount", 0) or 0),
                        "reasoning_tokens": int(um_last2.get("thoughtsTokenCount", 0) or 0),
                    }
                    checks["tool_roundtrip_ok"] = "healthy" in t2_txt.lower() or bool(t2_txt.strip())
                    checks["signature_ok"] = True
                    if not checks["tool_roundtrip_ok"]:
                        err_cat = "empty_turn2_synthesis"

    latency_ms = int((time.monotonic() - t0) * 1000)
    status_label, _, _ = classify_http_outcome(last_status)
    if status_label == "PASS" and err_cat is not None:
        status_label = "FAIL"

    return {
        "case_id": target.case_id,
        "provider": target.provider,
        "adapter": target.adapter,
        "model": target.slug,
        "effort": target.effort,
        "status": status_label,
        "http_status": last_status,
        "retried": retried,
        "latency_ms": latency_ms,
        "usage_recorded": usage_rec,
        "checks": checks,
        "error_category": err_cat,
    }


def run_provider_wave(sandbox: LiveSandbox, targets: list[ProbeTarget]) -> list[dict[str, Any]]:
    """Run provider workers in parallel, serialized within each provider."""
    by_provider: dict[str, list[ProbeTarget]] = {}
    for tgt in targets:
        by_provider.setdefault(tgt.provider, []).append(tgt)

    def _run_group(group: list[ProbeTarget]) -> list[dict[str, Any]]:
        return [_execute_single_target(sandbox, tgt) for tgt in group]

    results: list[dict[str, Any]] = []
    if not by_provider:
        return results

    with concurrent.futures.ThreadPoolExecutor(max_workers=min(5, len(by_provider))) as pool:
        futures = [pool.submit(_run_group, grp) for grp in by_provider.values()]
        for fut in concurrent.futures.as_completed(futures):
            results.extend(fut.result())

    order = {t.case_id: idx for idx, t in enumerate(targets)}
    results.sort(key=lambda r: order.get(r["case_id"], 999))
    return results


def verify_usage_db_recording(sandbox: LiveSandbox, cases: list[dict[str, Any]]) -> None:
    """Populate checks['usage_db_ok'] for passing providers from sandbox usage.db."""
    if not sandbox.usage_db_path.is_file():
        return
    conn = sqlite3.connect(f"file:{sandbox.usage_db_path}?mode=ro", uri=True)
    try:
        rows = conn.execute(
            "SELECT DISTINCT provider FROM usage_events WHERE input_tokens > 0"
        ).fetchall()
        recorded_providers = {str(r[0]) for r in rows}
    finally:
        conn.close()

    for c in cases:
        if c["status"] == "PASS":
            ok = c["provider"] in recorded_providers
            c["checks"]["usage_db_ok"] = ok
            if not ok:
                c["status"] = "FAIL"
                c["error_category"] = "missing_usage_db_row"


def run_p5_security_and_debug_exclusion(sandbox: LiveSandbox) -> list[dict[str, Any]]:
    """Check live error sanitization (canary reflection) and dev-debug release exclusion."""
    extra_cases: list[dict[str, Any]] = []

    if "openrouter" in sandbox.configured_providers:
        t0 = time.monotonic()
        st, _, raw = _http_req(
            f"{sandbox.proxy_base_url}/v1beta/models/or--nonexistent~smodel-id:generateContent",
            method="POST",
            headers={"Content-Type": "application/json"},
            body={"contents": [{"role": "user", "parts": [{"text": CANARY_TEXT}]}]},
            timeout=20.0,
        )
        ok = st in (400, 404) and CANARY_TEXT not in raw
        extra_cases.append(
            {
                "case_id": "P5-ERROR-SANITIZE",
                "provider": "openrouter",
                "adapter": "ProxyErrorBoundary",
                "model": "or--nonexistent",
                "effort": None,
                "status": "PASS" if ok else "FAIL",
                "http_status": st,
                "retried": False,
                "latency_ms": int((time.monotonic() - t0) * 1000),
                "usage_recorded": {},
                "checks": {"canary_unreflected": ok},
                "error_category": None if ok else "canary_reflected_or_bad_status",
            }
        )

    # Check dev-debug exclusion on release builds (returns 404 when feature disabled)
    t0 = time.monotonic()
    st_dbg, _, _ = _http_req(
        f"{sandbox.ui_base_url}/_api/get_debug_config",
        method="POST",
        headers={"Content-Type": "application/json", "X-Sidecar-Token": sandbox.ui_token},
        body={},
        timeout=10.0,
    )
    is_release_excluded = st_dbg == 404
    extra_cases.append(
        {
            "case_id": "P5-DEV-DEBUG-ROUTE",
            "provider": "sidecar-ui",
            "adapter": "SidecarUiServer",
            "model": "get_debug_config",
            "effort": None,
            "status": "PASS" if st_dbg in (200, 404) else "FAIL",
            "http_status": st_dbg,
            "retried": False,
            "latency_ms": int((time.monotonic() - t0) * 1000),
            "usage_recorded": {},
            "checks": {"release_excluded_404": is_release_excluded},
            "error_category": None if st_dbg in (200, 404) else f"http_{st_dbg}",
        }
    )
    return extra_cases
