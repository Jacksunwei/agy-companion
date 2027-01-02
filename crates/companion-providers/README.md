# `companion-providers`

Upstream LLM provider adapters, translators, Language Server RPC client, and loopback probe client for `agy-companion`.

## Modules

| File | Responsibility |
| --- | --- |
| `src/lib.rs` | `ProviderAdapter` trait, `ForwardRequest`/`ForwardResponse` (+ `ExtraUsageSlot`), Gemini helpers, re-exports |
| `src/dev_debug/` | (`dev-debug` only) `ACTIVE_DEBUG_RECORDER`, `UpstreamDebugRecorder`, zero-delay `tee_upstream_stream`, tests |
| `src/translate_common.rs` | Shared `CallIdCorrelator`, `normalize_gemini_schema`, `format_gemini_sse_frame`, and error-slug helpers |
| `src/chat_completions/` | Reusable `ChatCompletionAdapter<D>` + `ChatCompletionDialect` (`ChatCompletionCapabilities`, SSE/unary) |
| `src/responses/` | Reusable `ResponsesAdapter<D>` + `ResponsesDialect`, SSE/unary, `RoutingEffort`, `disable_reasoning`, `S2` |
| `src/anthropic_messages/` | Reusable `AnthropicMessagesAdapter<D>`; `RoutingEffort`, `ThinkingIntent`, `clamp_anthropic_tool_choice` |
| `src/tool_args/` | `ToolSchemas`: schema-guided repair of stringified nested tool-call arguments (`parameters` / `input_schema`) |
| `src/openrouter/` | `OpenRouterProvider` (`ChatCompletionAdapter` + canonical `or--` + ZDR), `/models` + `/endpoints/zdr`, `/key` |
| `src/openrouter/classify.rs` | Policy 3 coding-fitness tagging (`G1–G8`, `:online`) and active (`status == 0`) `/endpoints/zdr` parser |
| `src/http_client/` | `RotatingHttpClient`, outbound timeouts/keepalives, `Retry-After`/`RetryInfo`, and pre-commit connect retry |
| `src/ls_client/mod.rs` | Loopback zero-DNS Antigravity LS RPC client (`LsClient`, `LsSummaryStream`, quota & user-status lookups) |
| `src/ls_client/tests.rs` | Unit tests for `LsClient` CSRF headers, IPv6 latch, size/redirect guards, Connect streams, and quota DTOs |
| `src/gemini/mod.rs` | `GeminiAdapter<D>` (`GeminiProvider`), ALPN H2 keepalive, path rewrite, non-2xx pass-through, health/models |
| `src/gemini/dialect.rs` | `GeminiDialect` trait, `ResolvedGeminiModel`, and `AiStudioDialect` (`x-goog-api-key`, `gemini--` resolution) |
| `src/gemini/reasoning.rs` | `agyc:aistudio:v1:` signature codec, per-model `supports_xhigh_thinking`, and `thinkingConfig` normalization |
| `src/gemini/request.rs` | `normalize_gemini_request_body` (`64 MiB` cap, envelope/sig isolation, `BTreeMap` determinism, `cachedContent` safe) |
| `src/gemini/response.rs` | `rewrite_gemini_unary_or_array_body` (zero-copy fast-path or `agyc:aistudio:v1:` wrap on unary/array bodies) |
| `src/gemini/sse.rs` | `GeminiSseTranslator` & `GeminiSseByteStream` (zero-copy fast-path, `agyc:aistudio:v1:` wrap, `> 1 MiB` usage split) |
| `src/gemini/url.rs` | `EnvKeySource`, upstream URL normalization, SSRF/HTTPS/no-redirect guards (`S3`), and `?key=` stripping |
| `src/gemini/tests.rs` | Unit & mock-HTTP tests for `GeminiAdapter<AiStudioDialect>`, dialect, reasoning, request, SSE/unary, and URLs |
| `src/codex/mod.rs` | Codex module facade wiring `auth`, `provider`, `translate`, and `resilience_tests` |
| `src/codex/auth/mod.rs` | `CodexAuthManager` OAuth 2.0 + PKCE S256 login, S3 issuer checks, token exchange, and cross-process refresh lock |
| `src/codex/auth/callback.rs` | Loopback `127.0.0.1` callback listener (`S1`), static HTML responses, teardown, and 4-form manual paste parser |
| `src/codex/auth/jwt.rs` | Bounded JWT payload decoder, OpenAI claim/email sanitizers, and `CodexCredentials` builder |
| `src/codex/auth/tests.rs` | Unit tests for PKCE, S3 issuer validation, loopback/manual callback flows, JWT decoding, and refresh locking |
| `src/codex/translate/mod.rs` | Thin Codex compatibility shim delegating translation and error helpers to `responses/` and `translate_common` |
| `src/codex/translate/tests.rs` | Unit tests for Codex request/schema/reasoning translation, SSE/unary streaming, and error sanitization |
| `src/codex/provider/mod.rs` | `CodexDialect`, `CodexQuotaPublisher`, `CodexProvider` (`ResponsesAdapter` + `parse_routing_slug()` + 401 retry) |
| `src/codex/provider/tests.rs` | Unit tests for `CodexProvider`/`CodexDialect` URL guards, 401 refresh, quota capture, and health checks |
| `src/ollama/mod.rs` & `provider.rs` | `OllamaProvider` (`OllamaMode::{Cloud,Local}`, `/api/chat`, `parse_routing_slug()`, Cloud Bearer / Local keyless) |
| `src/ollama/provider_tests.rs` | Unit tests for `OllamaProvider` URL/S3 guards, auth redaction, health/models, forwarding, and routing |
| `src/ollama/local_catalog.rs` | In-memory `LocalOllamaCatalogCache`, `/api/tags` + `/api/show` parser, embedding filter, and `thinking` extraction |
| `src/ollama/local_tests.rs` | Wiremock tests for keyless Local Ollama discovery, `num_ctx`, local `format`, HF tags, and `C3` URL rejection |
| `src/ollama/translate.rs` | `Gemini GenerateContent <-> Ollama /api/chat` translator, `CallIdCorrelator`, `num_ctx`, `format`, thinking |
| `src/ollama/translate_tests.rs` | Unit tests for Ollama request/schema/thinking translation, NDJSON/unary responses, and prefix stability |
| `src/ollama/ndjson.rs` | Bounded `NdjsonLineDecoder` (`2 MiB` cap) and `NdjsonToGeminiSseStream` with sanitized mid-stream error frames |
| `src/ollama/quota.rs` | `OllamaQuotaClient` (`GET /api/balance`, `GET /api/usage`) and RFC 7231 `429 Retry-After` extraction |
| `src/opencode_go/dialect.rs` | `OpenCodeGoDialect`, `OpenCodeGoResponsesDialect`, `OpenCodeGoMessagesDialect` (`ocgo--` & legacy `ocgo-*`) |
| `src/opencode_go/provider.rs` | `OpenCodeGoProvider` composing all three shared adapters (3-way dispatch), `/v1/usage`, catalog refresh |
| `src/opencode_go/translate.rs` | Thinking-config → effort mapping and OpenCode Go upstream error sanitizing (incl. Anthropic slugs) |
| `src/opencode_go/tests.rs` | Unit tests for OpenCode Go credential caching, catalog refresh, chat/Responses forwarding, and usage |
| `src/opencode_go/messages_tests.rs` | Unit tests for Messages dialect/provider routing, auth, `ExtraUsageSlot`, and error slugs |
| `src/custom_openai/mod.rs` | `CustomOpenAiProvider` & `CustomOpenAiDialect` (`ChatCompletionAdapter`, `custom--`, optional key) |
| `src/custom_openai/url.rs` | `normalize_custom_openai_base_url` (empty→`/v1`, preserves `/v3`/`/v4`/custom prefixes, S3/no-proxy) |
| `src/custom_openai/discovery.rs` | `discover_custom_endpoint_models`, non-chat filter, `test_custom_endpoint_connection` (C1 sanitized) |
| `src/custom_openai/discovery_schema.rs` | Declarative ordered schema-fallback extractors for `/models` metadata (limits, modalities, effort) |
| `src/custom_openai/tests.rs` | Unit & wiremock tests for URL norm, `/models` discovery, `404` fallback, and DeepSeek tool-call echo |
| `src/deepseek/` | Official `deepseek.com` host guard (`mod.rs`), `GET /user/balance` fetcher/DTOs (`balance.rs`), and tests (`tests.rs`) |
| `src/anthropic_messages/tests.rs` | Tests: `ThinkingIntent` matrix, `clamp_anthropic_tool_choice`, caching |
| `src/probe_client.rs` | Pooled `LoopbackProxyClient` with `.no_proxy()`, `64 KiB` body cap, and `/health` / `/api/stats` evaluation |
