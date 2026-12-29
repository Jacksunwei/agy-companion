# `companion-proxy`

Loopback-only Axum HTTP proxy routing multi-provider requests and bridging Antigravity CloudCode RPCs in Hybrid Mode.

## Modules

| File | Responsibility |
| --- | --- |
| `src/lib.rs` | `ProxyState` & `ProxyStateOptions` seams, OpenRouter/bridge hooks, `WakeDetector`, loopback `S1` bind, `serve*` |
| `src/dev_debug/` | (`dev-debug` only) `DebugController` (hot-reload, async writer, TTL sweep), `DebugCaptureStream`, tests |
| `src/activity.rs` | `ActivityTracker`, `InFlightGuard`, and `TelemetryProvider` (incl. `CustomOpenAi`) for idle & cooldowns |
| `src/hot_reload.rs` | Non-blocking `HotReloadProvider` watching `config.json` and `auth/*.json` (incl. `custom-*.json`) |
| `src/rss.rs` | `RssSampler` coalescing `15s` TTL-cached current-process RSS memory measurements |
| `src/session.rs` | Passive single-pass `extract_request_session_context` reading `conversation_id` and workspace project path |
| `src/sse.rs` | Zero-buffering SSE/JSON stream tee extracting `usageMetadata` without mutating forwarded bytes (`S4`) |
| `src/stats/mod.rs` | In-memory atomic telemetry, `ProviderErrorTracker` (`429`/`5xx` cooldowns), and CloudCode status for `/api/stats` |
| `src/bridge/mod.rs` | Stateless `GET /_bridge/v1/provider-status` REST handler (`token` auth, strict query check, `16 KiB` cap) |
| `src/bridge/collect.rs` | Concurrent bounded provider subfetches and `provider_status` collection |
| `src/bridge/status.rs` | `provider_status` evaluator (quota windows, readiness, and rate-limit cooldowns) |
| `src/bridge/types.rs` | SQLite-free loader/fetcher hooks, `SidecarLsSnapshot` DTO, and `provider_status` wire schemas |
| `src/cloudcode/mod.rs` | `MAX_CLOUDCODE_CATALOG_BYTES` (`16 MiB`), `CloudCodeError`, response types, and CloudCode re-exports |
| `src/cloudcode/routing.rs` | `AccountRoute`, 8-entry SipHash-1-3 routing LRU, host-scoped header policy, and `validate_cloudcode_path` |
| `src/cloudcode/client.rs` | `CloudCodeClient` (`auto`/`fixed`, `RotatingHttpClient`, `.http1_only()`, `>=600s` stream timeout, `forward_raw`) |
| `src/cloudcode/metadata.rs` | Unified `execute_buffered_metadata_rpc` with daily/prod fallback and Enterprise `403` header-strip retry |
| `src/cloudcode/slots.rs` | Slots: M334..=399 Gem/Codex/Ol; M700..799 OR; M800..899 OCGo; M900..999 Local; M1000..1199; M1200..1299 Custom |
| `src/cloudcode/icons.rs` | 21-family `ModelIconFamily` SVG `data:image/svg+xml` registry (incl. xAI/StepFun/LongCat/Reflection) and sanitizer |
| `src/cloudcode/catalog.rs` | Multi-provider `fetchAvailableModels` merging, canonical `gemini-api://` `modelUrl` emission, and `groupedModels` |
| `src/cloudcode/openrouter_meta.rs` | OpenRouter CloudCode variant metadata hydration (vision, reasoning, and capped `maxOutputTokens`) |
| `src/cloudcode/ollama_local_meta.rs` | Local Ollama CloudCode variant metadata hydration (`/api/show` context/thinking, `num_ctx` override, icons) |
| `src/cloudcode/custom_openai_meta.rs` | Custom OpenAI-compatible CloudCode metadata (`<label> (<Provider Name>)`, capability thinking) |
| `src/routes/mod.rs` | `MAX_PROXY_BODY_BYTES` (`64 MiB`), `build_router` (incl. `/_bridge/v1/provider-status`), error helpers, `S7` headers |
| `src/routes/middleware.rs` | `GET`/`POST` guard (`405`), upfront/streaming `64 MiB` body limits (`413`), and inbound key/content-type checks |
| `src/routes/internal.rs` | `GET /health`, `GET /api/stats`, and `GET /v1beta/models` (all enabled providers + custom endpoints) |
| `src/routes/gemini.rs` | `POST /v1beta/models/{*rest}` `parse_routing_slug()` + `ProviderId` dispatch (`503` disabled custom) |
| `src/routes/cloudcode.rs` | `POST /v1internal:fetchAvailableModels` merging and `/v1internal:*` raw stream with `agyc:*` sig sanitization |
| `src/routes/thought_sig.rs` | CloudCode `agyc:*` foreign-signature sanitizer (`sanitize_cloudcode_agyc_thought_signatures`) with fast-path |
| `src/routes/tee.rs` | `UsageTeeMode`, `UsageOrigin` (incl. `CustomOpenAiProxy`), `UsageCollector` (`8 MiB`), `UsageTeeStream` |
| `src/*tests.rs` | Unit tests for `ProxyState`, `ActivityTracker`, `stats/`, `bridge/`, CloudCode, custom endpoints, routes |
