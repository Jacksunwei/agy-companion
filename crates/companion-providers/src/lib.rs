#![forbid(unsafe_code)]

pub mod anthropic_messages;
pub mod chat_completions;
pub mod codex;
pub mod custom_openai;
pub mod deepseek;
#[cfg(feature = "dev-debug")]
pub mod dev_debug;
pub mod gemini;
pub mod http_client;
pub mod ls_client;
pub mod ollama;
pub mod opencode_go;
pub mod openrouter;
pub mod probe_client;
pub mod responses;
pub mod tool_args;
pub(crate) mod translate_common;

use std::borrow::Cow;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use companion_core::{
    CURATED_GEMINI_MODELS, api_key_hint, is_discoverable_chat_model, is_supported_gemini_model,
    model_capability_sort_key,
};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use anthropic_messages::{
    ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, AnthropicMessagesAdapter, AnthropicMessagesDialect,
    AnthropicModelCapabilities, AnthropicSseTranslator, AnthropicStreamTranslation,
    AnthropicThinkingAccumulator, AnthropicThinkingBlock, AnthropicTranslatorConfig,
    DEFAULT_ANTHROPIC_MESSAGES_PATH, DEFAULT_ANTHROPIC_VERSION,
    DEFAULT_MAX_MESSAGES_SSE_EVENT_BYTES, ResolvedMessagesModel, clamp_anthropic_tool_choice,
    decode_anthropic_thinking_signature, encode_anthropic_thinking_signature,
    extract_safe_messages_error_fields, parse_gemini_messages_path, sanitize_messages_error_json,
    sanitize_messages_error_json_with_messages, scope_anthropic_thought_signature_prefix,
    synthesize_messages_response_id, translate_gemini_to_messages_request,
    translate_messages_unary_response,
};
pub use chat_completions::{
    CHAT_THOUGHT_SIGNATURE_PREFIX, ChatCompletionAdapter, ChatCompletionDialect,
    ChatCompletionSseTranslator, MaxTokensField, ObservedCallCost, ReasoningDetailsAccumulator,
    ReasoningRequestFormat, ResolvedChatModel, UsageCostObserver,
    decode_reasoning_details_signature, encode_reasoning_details_signature, parse_gemini_chat_path,
    sanitize_chat_completion_error_json, sanitize_chat_completion_error_json_with_hint,
    synthesize_chat_response_id, translate_chat_completion_unary_response,
    translate_gemini_to_chat_completions_request,
};
pub use codex::CodexQuotaPublisher;
pub use codex::auth::{
    CODEX_CALLBACK_PATH, CODEX_CALLBACK_PORT, CODEX_OAUTH_CLIENT_ID, CODEX_OAUTH_ORIGINATOR,
    CODEX_OAUTH_SCOPES, CodexAuth, CodexAuthManager, CodexAuthOptions, CodexLoginStart,
    DEFAULT_CODEX_LOGIN_TTL, DEFAULT_CODEX_OAUTH_ISSUER, DEFAULT_CODEX_OAUTH_TIMEOUT,
    DEFAULT_CODEX_REFRESH_MARGIN,
};
pub use codex::provider::{
    CODEX_CLIENT_VERSION, CODEX_OPENAI_BETA_HEADER, CODEX_ORIGINATOR_HEADER, CodexDialect,
    CodexProvider,
};
pub use codex::translate::{
    CodexSseTranslator, CodexStreamTranslation, DEFAULT_CODEX_INSTRUCTIONS,
    DEFAULT_MAX_CODEX_SSE_EVENT_BYTES, DEFAULT_MAX_TOOL_CALL_ARGS_BYTES,
    DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES, DEFAULT_MAX_UNARY_RESPONSE_BYTES,
    MAX_CODEX_CACHE_KEY_LEN, MAX_CODEX_CALL_ID_LEN, MAX_CONCURRENT_TOOL_CALLS,
    normalize_gemini_schema, sanitize_codex_error_json, translate_gemini_to_codex_request,
    translate_gemini_to_codex_request_with_cache_key,
};
pub use custom_openai::{
    CustomEndpointTestOutcome, CustomModelsDiscoveryOutcome, CustomOpenAiDialect,
    CustomOpenAiProvider, DEFAULT_CUSTOM_DISCOVERY_TIMEOUT, DiscoveredCustomModel,
    MAX_CUSTOM_DISCOVERY_BODY_BYTES, MAX_DISCOVERED_CUSTOM_MODELS, custom_endpoint_models_list,
    discover_custom_endpoint_models, normalize_custom_openai_base_url,
    normalize_custom_openai_base_url_str, test_custom_endpoint_connection,
};
pub use deepseek::{
    DEFAULT_DEEPSEEK_BALANCE_TIMEOUT, DeepSeekBalanceSnapshot, DeepSeekCurrencyBalance,
    MAX_DEEPSEEK_BALANCE_BODY_BYTES, deepseek_balance_url, fetch_deepseek_balance,
    fetch_deepseek_balance_from_url, is_deepseek_balance_auth_error, is_deepseek_official_host,
};
pub use gemini::{
    AISTUDIO_THOUGHT_SIGNATURE_PREFIX, AiStudioDialect, GEMINI_API_KEY_ENV_VAR, GeminiAdapter,
    GeminiDialect, GeminiProvider, ResolvedGeminiModel,
};
pub use http_client::{
    CODEX_H2_KEEPALIVE_INTERVAL, CODEX_H2_KEEPALIVE_TIMEOUT, ConnectRetryError,
    MAX_ERROR_CHAIN_DEPTH, MAX_RETRY_AFTER_HEADER_BYTES, MAX_RETRY_INFO_DELAY_SECS,
    MAX_SANITIZED_ERROR_BYTES, OUTBOUND_H2_KEEPALIVE_INTERVAL, OUTBOUND_H2_KEEPALIVE_TIMEOUT,
    OUTBOUND_MAX_CONNECT_TIMEOUT, OUTBOUND_POOL_IDLE_TIMEOUT, OUTBOUND_TCP_KEEPALIVE,
    OUTBOUND_USER_AGENT, PRECOMMIT_CONNECT_RETRY_DELAY, PRECOMMIT_CONNECT_RETRY_MAX_ELAPSED,
    RotatingHttpClient, attach_retry_info, classify_reqwest_error_kind,
    format_sanitized_error_chain, format_sanitized_reqwest_error, is_precommit_connect_retryable,
    parse_retry_after_ms, send_with_connect_retry, validate_retry_after_header,
};
pub use ls_client::{
    ANTIGRAVITY_CSRF_TOKEN_ENV_VAR, ANTIGRAVITY_LS_ADDRESS_ENV_VAR, DEFAULT_LS_CONNECT_TIMEOUT,
    DEFAULT_LS_UNARY_TIMEOUT, HEADER_ANTIGRAVITY_CSRF_TOKEN, HEADER_CODEIUM_CSRF_TOKEN,
    LsChatModelMetadata, LsChatStartMetadata, LsClient, LsContextWindowMetadata,
    LsContextWindowOption, LsError, LsGeneratorMetadata, LsModelConfig, LsModelInfo,
    LsModelOrAlias, LsModelQuotaInfo, LsModelUsage, LsPlanInfo, LsPlanStatus, LsQuotaBucket,
    LsQuotaGroup, LsResponseHeaderFingerprint, LsRetryInfo, LsStepMetadata, LsSummaryDelta,
    LsSummaryStream, LsTrajectoryMetadata, LsTrajectoryStep, LsTrajectorySummary,
    LsUserQuotaSummary, LsUserStatus, LsUserTier, LsWorkspace, LsWorkspaceRepository,
    MAX_LS_MODEL_CONFIG_BYTES, MAX_LS_RESPONSE_BYTES, TRAJECTORY_VERBOSITY_PROD_UI,
};
pub use ollama::{
    DEFAULT_LOCAL_OLLAMA_CATALOG_TTL, DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT,
    DEFAULT_MAX_NDJSON_LINE_BYTES, DEFAULT_OLLAMA_QUOTA_TIMEOUT, LocalOllamaCatalogCache,
    LocalOllamaCatalogSnapshot, LocalOllamaShowMetadata, LocalOllamaTagSummary,
    MAX_LOCAL_OLLAMA_SHOW_BODY_BYTES, MAX_LOCAL_OLLAMA_SHOW_CONCURRENCY, MAX_OLLAMA_CALL_ID_LEN,
    MAX_OLLAMA_QUOTA_BODY_BYTES, NdjsonByteStream, NdjsonLineDecoder, NdjsonToGeminiSseStream,
    OllamaChatMessage, OllamaChatRequest, OllamaChatResponse, OllamaMode, OllamaNdjsonTranslator,
    OllamaOptions, OllamaProvider, OllamaQuotaClient, OllamaQuotaError, OllamaResponseMessage,
    OllamaResponseToolCall, OllamaResponseToolFunction, OllamaStreamTranslation, OllamaThinkValue,
    OllamaTool, OllamaToolCall, OllamaToolCallFunction, OllamaToolFunction, OllamaUsageBucket,
    OllamaUsageRange, OllamaUsageSnapshot, OllamaUsageTotals, curated_ollama_models_list,
    merge_tag_and_show, parse_balance_response, parse_gemini_ollama_path,
    parse_local_ollama_show_response, parse_local_ollama_tags, parse_usage_response,
    sanitize_ollama_error_json, synthesize_ollama_response_id, translate_gemini_to_ollama_request,
    translate_ollama_unary_response,
};
pub use opencode_go::{
    OPENCODE_GO_NOT_AUTHENTICATED_MSG, OPENCODE_GO_USAGE_ERROR_TTL, OPENCODE_GO_USAGE_TTL,
    OpenCodeGoProvider, OpenCodeGoUsage, OpenCodeGoUsageCache, OpenCodeGoUsageSnapshot,
    OpenCodeGoUsageWindow, enable_opencode_go_catalog_refresh, opencode_go_models_list,
};
pub use openrouter::{
    CodingFilterReason, DEFAULT_OPENROUTER_CATALOG_TTL, DEFAULT_OPENROUTER_METADATA_TIMEOUT,
    MAX_OPENROUTER_KEY_BODY_BYTES, MAX_OPENROUTER_MODELS_BODY_BYTES, MAX_OPENROUTER_ZDR_BODY_BYTES,
    OPENROUTER_HTTP_REFERER, OPENROUTER_X_TITLE, OpenRouterCatalogCache,
    OpenRouterCatalogPriceObserver, OpenRouterCatalogSnapshot, OpenRouterDialect,
    OpenRouterKeyInfo, OpenRouterModelInfo, OpenRouterModelPricing, OpenRouterProvider,
    OpenRouterZdrStatus, classify_coding_fitness, curated_openrouter_models_list,
    fetch_openrouter_key_info, filter_openrouter_models, has_colon_modifier,
    parse_non_negative_usd_rate, parse_openrouter_key_info, parse_openrouter_models_response,
    parse_openrouter_zdr_endpoints_response,
};
pub use probe_client::{
    DEFAULT_PROBE_TIMEOUT, HealthEvaluation, LoopbackProxyClient, MAX_PROBE_BODY_BYTES, ProbeError,
    evaluate_health,
};
pub use responses::{
    DEFAULT_MAX_RESPONSES_SSE_EVENT_BYTES, PreparedRequestAuth, RESPONSES_THOUGHT_SIGNATURE_PREFIX,
    ResolvedResponsesModel, ResponsesAdapter, ResponsesDialect, ResponsesSseTranslator,
    ResponsesStreamTranslation, ResponsesTranslatorConfig, SystemPromptMode, UnaryGeminiAggregator,
    parse_gemini_responses_path, sanitize_responses_error_json,
    translate_gemini_to_responses_request, translate_responses_unary_json,
};

/// Boxed `Send` future enabling dyn-compatible (`Arc<dyn ProviderAdapter>`) async traits
/// under Rust Edition 2024 without an external macro dependency.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Unbuffered upstream response byte stream compatible directly with `axum::body::Body::from_stream`.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, ProviderError>> + Send>>;

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("invalid request path: {0}")]
    InvalidPath(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("invalid provider configuration: {0}")]
    InvalidConfig(String),
    #[error(
        "missing Gemini API key: configure it in Antigravity Companion settings (auth/gemini.json) or set GEMINI_API_KEY"
    )]
    MissingApiKey,
    #[error("{0}")]
    NotAuthenticated(String),
    #[error("{0}")]
    AuthExpired(String),
    #[error("OAuth error: {0}")]
    OAuth(String),
    #[error("credential store error: {0}")]
    AuthStore(String),
    #[error("upstream provider request failed: {0}")]
    Upstream(String),
}

#[derive(Clone, PartialEq, Eq)]
pub struct ForwardRequest {
    pub path_and_query: String,
    pub body: Bytes,
    pub content_type: Option<String>,
    pub api_key_override: Option<String>,
    pub conversation_id: Option<String>,
}

fn redact_path_and_query_for_debug(path_and_query: &str) -> Cow<'_, str> {
    match path_and_query.split_once('?') {
        Some((raw_path, _)) => Cow::Owned(format!("{raw_path}?<redacted>")),
        None => Cow::Borrowed(path_and_query),
    }
}

impl fmt::Debug for ForwardRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForwardRequest")
            .field(
                "path_and_query",
                &redact_path_and_query_for_debug(&self.path_and_query),
            )
            .field("body_len", &self.body.len())
            .field("content_type", &self.content_type)
            .field(
                "api_key_override",
                &api_key_hint(self.api_key_override.as_deref()),
            )
            .field("conversation_id", &self.conversation_id)
            .finish()
    }
}

/// Thread-safe sideband slot populated by adapters (such as Anthropic Messages) to pass
/// auxiliary usage counters (e.g. `cache_write_tokens`) to downstream telemetry without adding
/// non-Gemini fields to the translated JSON stream.
#[derive(Debug, Default)]
pub struct ExtraUsageSlot {
    cache_write_tokens: AtomicU64,
}

impl ExtraUsageSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_cache_write_tokens(&self, tokens: u64) {
        self.cache_write_tokens.store(tokens, Ordering::Release);
    }

    pub fn cache_write_tokens(&self) -> u64 {
        self.cache_write_tokens.load(Ordering::Acquire)
    }
}

pub struct ForwardResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub retry_after: Option<String>,
    pub stream: ByteStream,
    pub extra_usage: Option<Arc<ExtraUsageSlot>>,
}

impl fmt::Debug for ForwardResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForwardResponse")
            .field("status", &self.status)
            .field("content_type", &self.content_type)
            .field("retry_after", &self.retry_after)
            .field("stream", &"<ByteStream>")
            .field(
                "extra_usage",
                &self
                    .extra_usage
                    .as_ref()
                    .map(|slot| slot.cache_write_tokens()),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiModelInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_token_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_token_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_generation_methods: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiModelList {
    #[serde(default)]
    pub models: Vec<GeminiModelInfo>,
}

const DEFAULT_GATEWAY_INPUT_TOKEN_LIMIT: u64 = 1_048_576;
const DEFAULT_GATEWAY_OUTPUT_TOKEN_LIMIT: u64 = 65_536;

fn make_curated_model_info(id: &str, display_name: Option<&str>) -> GeminiModelInfo {
    GeminiModelInfo {
        name: format!("models/{id}"),
        display_name: Some(display_name.unwrap_or(id).to_string()),
        description: None,
        input_token_limit: Some(DEFAULT_GATEWAY_INPUT_TOKEN_LIMIT),
        output_token_limit: Some(DEFAULT_GATEWAY_OUTPUT_TOKEN_LIMIT),
        supported_generation_methods: vec!["generateContent".to_string()],
        thinking: Some(true),
    }
}

/// Builds the curated Gemini 4 & 3 model catalog for `GET /v1beta/models` fallback,
/// placing `default_model` first when provided and valid.
pub fn curated_gemini_models(default_model: Option<&str>) -> GeminiModelList {
    let mut models: Vec<GeminiModelInfo> = CURATED_GEMINI_MODELS
        .iter()
        .map(|m| make_curated_model_info(m.id, Some(m.display_name)))
        .collect();
    filter_and_order_models(std::mem::take(&mut models), default_model)
}

/// Filters upstream or curated models to chat-capable Gemini 3 & 4 entries, deduplicates by ID,
/// ensures required Antigravity Gateway discovery fields are populated, and places `default_model`
/// first so Antigravity App selects it as the default model.
pub fn filter_and_order_models(
    raw_models: Vec<GeminiModelInfo>,
    default_model: Option<&str>,
) -> GeminiModelList {
    let mut seen = std::collections::HashSet::new();
    let mut filtered = Vec::new();

    for mut entry in raw_models {
        let clean_id = entry
            .name
            .trim()
            .strip_prefix("models/")
            .unwrap_or(entry.name.trim())
            .to_string();
        if clean_id.is_empty() || !is_discoverable_chat_model(&clean_id) {
            continue;
        }
        if !entry.supported_generation_methods.is_empty()
            && !entry
                .supported_generation_methods
                .iter()
                .any(|m| m == "generateContent")
        {
            continue;
        }
        if !seen.insert(clean_id.clone()) {
            continue;
        }
        entry.name = format!("models/{clean_id}");
        if entry.display_name.as_deref().is_none_or(str::is_empty) {
            let curated_label = CURATED_GEMINI_MODELS
                .iter()
                .find(|m| m.id == clean_id)
                .map(|m| m.display_name.to_string());
            entry.display_name = Some(curated_label.unwrap_or_else(|| clean_id.clone()));
        }
        if entry.supported_generation_methods.is_empty() {
            entry.supported_generation_methods = vec!["generateContent".to_string()];
        }
        if entry.thinking.is_none() {
            entry.thinking = Some(true);
        }
        filtered.push(entry);
    }

    filtered.sort_by(|a, b| {
        model_capability_sort_key(&a.name).cmp(&model_capability_sort_key(&b.name))
    });

    if let Some(raw_default) = default_model.map(str::trim).filter(|s| !s.is_empty()) {
        let default_id = raw_default.strip_prefix("models/").unwrap_or(raw_default);
        if is_supported_gemini_model(default_id) {
            let target_name = format!("models/{default_id}");
            if let Some(pos) = filtered.iter().position(|m| m.name == target_name) {
                let item = filtered.remove(pos);
                filtered.insert(0, item);
            } else {
                let curated_label = CURATED_GEMINI_MODELS
                    .iter()
                    .find(|m| m.id == default_id)
                    .map(|m| m.display_name);
                filtered.insert(0, make_curated_model_info(default_id, curated_label));
            }
        }
    }

    GeminiModelList { models: filtered }
}

pub trait ProviderAdapter: Send + Sync {
    fn name(&self) -> &'static str;

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>>;

    fn health_check(&self) -> BoxFuture<'_, Result<(), ProviderError>>;

    fn list_models(
        &self,
        _api_key_override: Option<String>,
    ) -> BoxFuture<'_, Result<GeminiModelList, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::Upstream(
                "upstream model discovery not implemented".to_string(),
            ))
        })
    }
}

#[cfg(test)]
pub(crate) fn alloc_test_loopback_port() -> u16 {
    use std::collections::HashSet;
    use std::net::{Ipv4Addr, TcpListener as StdTcpListener};
    use std::sync::{Mutex, OnceLock};

    const RANGE_START: u16 = 16_000;
    const RANGE_END: u16 = 19_999;
    const RANGE_SPAN: u16 = RANGE_END - RANGE_START + 1;
    const BLOCK_STRIDE: u32 = 50;

    struct PortAllocator {
        cursor: u16,
        claimed: HashSet<u16>,
    }

    static ALLOCATOR: OnceLock<Mutex<PortAllocator>> = OnceLock::new();
    let allocator = ALLOCATOR.get_or_init(|| {
        let blocks = u32::from(RANGE_SPAN) / BLOCK_STRIDE;
        let initial_offset =
            u16::try_from((std::process::id() % blocks) * BLOCK_STRIDE).unwrap_or(0);
        Mutex::new(PortAllocator {
            cursor: initial_offset,
            claimed: HashSet::new(),
        })
    });

    let mut state = allocator.lock().expect("lock test loopback port allocator");
    for _ in 0..RANGE_SPAN {
        let candidate = RANGE_START + state.cursor;
        state.cursor = (state.cursor + 1) % RANGE_SPAN;
        if state.claimed.contains(&candidate) {
            continue;
        }
        if StdTcpListener::bind((Ipv4Addr::LOCALHOST, candidate)).is_ok() {
            state.claimed.insert(candidate);
            return candidate;
        }
    }

    panic!(
        "unable to allocate loopback port in {RANGE_START}..={RANGE_END} (claimed={})",
        state.claimed.len()
    );
}

/// Spawns a loopback TCP server that immediately writes invalid TLS bytes (`NOT_TLS\r\n`) and
/// closes each accepted socket, causing `reqwest` `https://` clients to fail in `< 2ms` with
/// `err.is_connect() && !err.is_timeout()` deterministically across macOS, Linux, and Windows
/// (avoiding Windows' ~2s loopback `WSAECONNREFUSED` SYN-retransmit latency).
#[cfg(test)]
pub(crate) async fn spawn_instant_connect_fail_https_server() -> (
    String,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind instant-fail TLS loopback listener");
    let addr = listener.local_addr().expect("instant-fail local addr");
    let accepted = Arc::new(AtomicUsize::new(0));
    let accepted_clone = Arc::clone(&accepted);
    let handle = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            accepted_clone.fetch_add(1, Ordering::SeqCst);
            let _ = socket.write_all(b"NOT_TLS\r\n").await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("https://{addr}"), accepted, handle)
}
