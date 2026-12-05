# `companion-providers`

Upstream LLM provider adapters, translators, Language Server RPC client, and loopback probe client for `agy-companion`.

## Modules

| File | Responsibility |
| --- | --- |
| `src/lib.rs` | `ProviderAdapter` trait, `ForwardRequest`/`ForwardResponse`, Gemini catalog helpers, and module re-exports |
| `src/http_client/` | `RotatingHttpClient`, outbound timeouts/keepalives, `Retry-After`/`RetryInfo`, and pre-commit connect retry |
| `src/ls_client.rs` | Loopback zero-DNS Antigravity LS RPC client (`LsClient`, `LsSummaryStream`, quota & user-status lookups) |
| `src/gemini/mod.rs` | Raw `reqwest` `GeminiProvider` with zero compression (`S4`), `x-goog-api-key` auth, and sanitized errors |
| `src/gemini/url.rs` | `EnvKeySource`, upstream URL normalization, SSRF/HTTPS/no-redirect guards (`S3`), and `?key=` stripping |
| `src/gemini/tests.rs` | Unit tests for `GeminiProvider` URL/header validation, auth, streaming pass-through, and model discovery |
| `src/codex/mod.rs` & `auth.rs` | Codex OAuth 2.0 + PKCE S256 login (`CodexAuthManager`), loopback callback, JWT decoding, and refresh lock |
| `src/codex/translate/mod.rs` | Codex translator facade re-exporting request, reasoning, SSE, unary, and error contracts |
| `src/codex/translate/request.rs` | Gemini GenerateContent -> Codex Responses request mapper, `CallIdCorrelator`, and schema normalizer |
| `src/codex/translate/reasoning.rs` | Codex `thinkingConfig` effort mapping and `agyc:codex:v1:` encrypted `thoughtSignature` codec |
| `src/codex/translate/response.rs` | Bounded `UnaryGeminiAggregator` and sanitized Codex error JSON/slug extractors (`S2`) |
| `src/codex/translate/sse.rs` | Bounded `CodexSseTranslator` (`Codex Responses SSE -> Gemini SSE`) and `format_gemini_sse_frame` |
| `src/codex/translate/tests.rs` | Unit tests for Codex request/schema/reasoning translation, SSE/unary streaming, and error sanitization |
| `src/codex/provider.rs` | `CodexProvider` implementing `ProviderAdapter` with S3/S4 HTTP client and single `401` forced-refresh retry |
| `src/ollama/mod.rs` & `provider.rs` | `OllamaProvider` implementing `ProviderAdapter` (`/api/chat`, Bearer auth, `/api/tags`, `/api/show`, `/api/balance`) |
| `src/ollama/translate.rs` | Direct `Gemini GenerateContent <-> Ollama /api/chat` translator, tool `CallIdCorrelator`, and thinking mapping |
| `src/ollama/ndjson.rs` | Bounded `NdjsonLineDecoder` (`2 MiB` cap) and `NdjsonToGeminiSseStream` with sanitized mid-stream error frames |
| `src/ollama/quota.rs` | `OllamaQuotaClient` (`GET /api/balance`, `GET /api/usage`) and RFC 7231 `429 Retry-After` extraction |
| `src/probe_client.rs` | Pooled `LoopbackProxyClient` with `.no_proxy()`, `64 KiB` body cap, and `/health` / `/api/stats` evaluation |
