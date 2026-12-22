# `companion-proxy`

Loopback-only Axum HTTP proxy routing multi-provider requests and bridging Antigravity CloudCode RPCs in Hybrid Mode.

## Modules

| File | Responsibility |
| --- | --- |
| `src/lib.rs` | `ProxyState` & `ProxyStateOptions` seams, OpenRouter/RO-snapshot hooks, `WakeDetector`, loopback `S1` bind, `serve*` |
| `src/dev_debug/` | (`dev-debug` only) `DebugController` (hot-reload, async writer, TTL sweep), `DebugCaptureStream`, tests |
| `src/activity.rs` | `ActivityTracker`, `InFlightGuard`, and per-provider atomic `ProviderInFlightMap` counters |
| `src/hot_reload.rs` | Non-blocking `HotReloadProvider` watching `config.json` and `auth/{gemini,codex,ollama,openrouter,opencode-go}.json` |
| `src/rss.rs` | `RssSampler` coalescing `15s` TTL-cached current-process RSS memory measurements |
| `src/session.rs` | Passive single-pass `extract_request_session_context` reading `conversation_id` and workspace project path |
| `src/sse.rs` | Zero-buffering SSE/JSON stream tee extracting `usageMetadata` without mutating forwarded bytes (`S4`) |
| `src/stats/mod.rs` | In-memory atomic telemetry, `ProviderErrorTracker` (`429`/`5xx` cooldowns), and CloudCode status for `/api/stats` |
| `src/bridge/mod.rs` | Stateless `POST /_bridge/v1/mcp` JSON-RPC router (`ro_token` auth, `X-Agyc-Tools-Hash`, `64 KiB` body cap) |
| `src/bridge/status.rs` | `provider_status` evaluator (dispatch mode, live quotas, concurrency/cooldowns, callable `McpModelVariant` list) |
| `src/bridge/find.rs` | `find_models` evaluator (provider, query, `zdr_only`/`local_only`, capability/context filters, unavailable reasons) |
| `src/bridge/types.rs` | SQLite-free loader/fetcher hooks, `SidecarRoSnapshot` DTO, and `provider_status` / `find_models` wire schemas |
| `src/cloudcode/mod.rs` | `MAX_CLOUDCODE_CATALOG_BYTES` (`16 MiB`), `CloudCodeError`, response types, and CloudCode re-exports |
| `src/cloudcode/routing.rs` | `AccountRoute`, 8-entry SipHash-1-3 routing LRU, host-scoped header policy, and `validate_cloudcode_path` |
| `src/cloudcode/client.rs` | `CloudCodeClient` (`auto`/`fixed`, `RotatingHttpClient`, `.http1_only()`, `>=600s` stream timeout, `forward_raw`) |
| `src/cloudcode/metadata.rs` | Unified `execute_buffered_metadata_rpc` with daily/prod fallback and Enterprise `403` header-strip retry |
| `src/cloudcode/slots.rs` | ThinkingVariant; Gem/Codex/Ollama M334..=M399; M700..=M799 OR; M800..=M899 OCGo; M900..=M999 Local; M1000..=M1099 Helium |
| `src/cloudcode/icons.rs` | 21-family `ModelIconFamily` SVG `data:image/svg+xml` registry (incl. xAI/StepFun/LongCat/Reflection) and sanitizer |
| `src/cloudcode/catalog.rs` | Multi-provider `fetchAvailableModels` merging, canonical `gemini-api://` `modelUrl` emission, and `groupedModels` |
| `src/cloudcode/openrouter_meta.rs` | OpenRouter CloudCode variant metadata hydration (vision, reasoning, and capped `maxOutputTokens`) |
| `src/cloudcode/ollama_local_meta.rs` | Local Ollama CloudCode variant metadata hydration (`/api/show` context/thinking, `num_ctx` override, icons) |
| `src/routes/mod.rs` | `MAX_PROXY_BODY_BYTES` (`64 MiB`), `build_router` (incl. `/_bridge/v1/mcp`), error helpers, `S7` headers |
| `src/routes/middleware.rs` | `GET`/`POST` guard (`405`), upfront/streaming `64 MiB` body limits (`413`), and inbound key/content-type checks |
| `src/routes/internal.rs` | `GET /health`, `GET /api/stats`, and `GET /v1beta/models` (Gemini + enabled Ollama, Local, OpenRouter & OCGo) |
| `src/routes/gemini.rs` | `POST /v1beta/models/{*rest}` `parse_routing_slug()` + `ProviderId` dispatch, full-slug forward, `401` + tee |
| `src/routes/cloudcode.rs` | `POST /v1internal:fetchAvailableModels` merging and `/v1internal:*` raw stream with `agyc:*` sig sanitization |
| `src/routes/thought_sig.rs` | CloudCode `agyc:*` foreign-signature sanitizer (`sanitize_cloudcode_agyc_thought_signatures`) with fast-path |
| `src/routes/tee.rs` | `UsageTeeMode`, `UsageCollector` (`8 MiB` JSON cap), `TrackedStream`, and `UsageTeeStream` abort logging |
| `src/*tests.rs` | Unit tests for `ProxyState`, `ActivityTracker`, `stats/`, `bridge/`, CloudCode, and route guards |
