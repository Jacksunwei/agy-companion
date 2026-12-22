use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use bytes::{Buf, BytesMut};
use companion_core::{CoreError, CsrfToken, LsEndpoint, LsHost};
use http::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
};
use serde::de::{self, DeserializeOwned, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

use crate::http_client::OUTBOUND_USER_AGENT;

pub const ANTIGRAVITY_LS_ADDRESS_ENV_VAR: &str = "ANTIGRAVITY_LS_ADDRESS";
pub const ANTIGRAVITY_CSRF_TOKEN_ENV_VAR: &str = "ANTIGRAVITY_CSRF_TOKEN";

pub const HEADER_ANTIGRAVITY_CSRF_TOKEN: &str = "x-antigravity-csrf-token";
pub const HEADER_CODEIUM_CSRF_TOKEN: &str = "x-codeium-csrf-token";
pub const HEADER_CONNECT_PROTOCOL_VERSION: &str = "connect-protocol-version";
pub const HEADER_CONNECT_ACCEPT_ENCODING: &str = "connect-accept-encoding";
pub const HEADER_CONNECT_CONTENT_ENCODING: &str = "connect-content-encoding";

pub const DEFAULT_LS_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
pub const DEFAULT_LS_UNARY_TIMEOUT: Duration = Duration::from_secs(5);

pub const MAX_LS_MODEL_CONFIG_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_LS_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// `CLIENT_TRAJECTORY_VERBOSITY_PROD_UI` enum value in `jetski_cortex_pb`.
pub const TRAJECTORY_VERBOSITY_PROD_UI: u32 = 2;

const RPC_GET_CASCADE_MODEL_CONFIG_DATA: &str =
    "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData";
const RPC_GET_CASCADE_TRAJECTORY_STEPS: &str =
    "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps";
const RPC_GET_CASCADE_TRAJECTORY_GENERATOR_METADATA: &str =
    "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata";
const RPC_GET_ALL_CASCADE_TRAJECTORIES: &str =
    "/exa.language_server_pb.LanguageServerService/GetAllCascadeTrajectories";
const RPC_JETBOX_SUBSCRIBE_TO_SUMMARIES: &str =
    "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries";
const RPC_GET_USER_STATUS: &str = "/exa.language_server_pb.LanguageServerService/GetUserStatus";
const RPC_RETRIEVE_USER_QUOTA_SUMMARY: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const RPC_GET_AVAILABLE_MODELS: &str =
    "/exa.language_server_pb.LanguageServerService/GetAvailableModels";

const CONNECT_STREAM_EMPTY_JSON_ENVELOPE: [u8; 7] = [0x00, 0x00, 0x00, 0x00, 0x02, b'{', b'}'];
const CONNECT_FLAG_COMPRESSED: u8 = 0x01;
const CONNECT_FLAG_END_STREAM: u8 = 0x02;
const CONNECT_ENVELOPE_HEADER_BYTES: usize = 5;

const FAMILY_UNRESOLVED: u8 = 0;
const FAMILY_IPV4: u8 = 1;
const FAMILY_IPV6: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LsError {
    #[error("invalid Antigravity LS endpoint: {0}")]
    InvalidEndpoint(String),
    #[error("invalid Antigravity CSRF token")]
    InvalidToken,
    #[error("failed to build loopback Antigravity LS HTTP client")]
    ClientBuild,
    #[error("Antigravity LS {rpc} request timed out")]
    Timeout { rpc: &'static str },
    #[error("Antigravity LS {rpc} unreachable (connection failed)")]
    Connect { rpc: &'static str },
    #[error("Antigravity LS {rpc} redirect rejected")]
    Redirect { rpc: &'static str },
    #[error("Antigravity LS {rpc} transport error")]
    Transport { rpc: &'static str },
    #[error("Antigravity LS {rpc} unauthenticated")]
    Unauthenticated { rpc: &'static str },
    #[error("Antigravity LS {rpc} permission denied")]
    PermissionDenied { rpc: &'static str },
    #[error("Antigravity LS {rpc} unimplemented")]
    Unimplemented { rpc: &'static str },
    #[error("Antigravity LS {rpc} returned HTTP {status}")]
    HttpStatus { rpc: &'static str, status: u16 },
    #[error("Antigravity LS {rpc} returned Connect error '{code}'")]
    ConnectError { rpc: &'static str, code: String },
    #[error("Antigravity LS {rpc} returned unsupported compressed encoding")]
    UnsupportedCompression { rpc: &'static str },
    #[error("Antigravity LS {rpc} response exceeded {max_bytes}-byte size limit")]
    ResponseTooLarge { rpc: &'static str, max_bytes: usize },
    #[error("Antigravity LS {rpc} returned invalid JSON")]
    InvalidJson { rpc: &'static str },
    #[error("Antigravity LS {rpc} returned malformed Connect frame")]
    InvalidFrame { rpc: &'static str },
}

// ---------------------------------------------------------------------------
// Custom proto3 JSON deserializers (string OR numeric integers, zero Value)
// ---------------------------------------------------------------------------

fn deserialize_u64_from_str_or_num<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    struct U64Visitor;

    impl<'de> Visitor<'de> for U64Visitor {
        type Value = u64;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a u64, integer, numeric string, or null")
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(v)
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok(if v < 0 { 0 } else { v as u64 })
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Ok(0);
            }
            let parsed = trimmed
                .parse::<i128>()
                .map_err(|_| E::custom("invalid integer string"))?;
            if parsed <= 0 {
                Ok(0)
            } else if parsed > i128::from(u64::MAX) {
                Ok(u64::MAX)
            } else {
                Ok(parsed as u64)
            }
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(0)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(0)
        }
    }

    deserializer.deserialize_any(U64Visitor)
}

fn deserialize_u32_from_str_or_num<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    let val = deserialize_u64_from_str_or_num(deserializer)?;
    Ok(u32::try_from(val).unwrap_or(u32::MAX))
}

fn deserialize_vec_u32_from_str_or_num<'de, D>(deserializer: D) -> Result<Vec<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    struct U32Item(u32);
    impl<'de> Deserialize<'de> for U32Item {
        fn deserialize<D2: Deserializer<'de>>(d: D2) -> Result<Self, D2::Error> {
            deserialize_u32_from_str_or_num(d).map(Self)
        }
    }

    struct VecU32Visitor;
    impl<'de> Visitor<'de> for VecU32Visitor {
        type Value = Vec<u32>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a sequence of u32 or numeric strings, or null")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(U32Item(v)) = seq.next_element()? {
                out.push(v);
            }
            Ok(out)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
    }

    deserializer.deserialize_any(VecU32Visitor)
}

fn deserialize_i32_from_str_or_num<'de, D>(deserializer: D) -> Result<i32, D::Error>
where
    D: Deserializer<'de>,
{
    struct I32Visitor;

    impl<'de> Visitor<'de> for I32Visitor {
        type Value = i32;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an i32, integer, numeric string, or null")
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok(v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(i32::try_from(v).unwrap_or(i32::MAX))
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Ok(0);
            }
            let parsed = trimmed
                .parse::<i64>()
                .map_err(|_| E::custom("invalid i32 string"))?;
            Ok(parsed.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(0)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(0)
        }
    }

    deserializer.deserialize_any(I32Visitor)
}

fn deserialize_opt_string_or_i64<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptStringOrI64Visitor;

    impl<'de> Visitor<'de> for OptStringOrI64Visitor {
        type Value = Option<String>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string, integer enum value, or null")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            if v.is_empty() {
                Ok(None)
            } else {
                Ok(Some(v.to_string()))
            }
        }

        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            if v.is_empty() { Ok(None) } else { Ok(Some(v)) }
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }
    }

    deserializer.deserialize_any(OptStringOrI64Visitor)
}

// ---------------------------------------------------------------------------
// Strict Allowlist Serde DTOs (ZERO serde_json::Value, NO deny_unknown_fields)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsModelOrAlias {
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsContextWindowOption {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub expensive: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsModelQuotaInfo {
    #[serde(default)]
    pub remaining_fraction: Option<f64>,
    #[serde(default)]
    pub reset_time: Option<String>,
}

impl LsModelQuotaInfo {
    /// Parses the RFC 3339 `resetTime` into Unix epoch milliseconds.
    pub fn reset_time_ms(&self) -> Option<u64> {
        let raw = self.reset_time.as_deref()?.trim();
        let parsed = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
        u64::try_from(parsed.timestamp_millis()).ok()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsModelConfig {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub model_or_alias: Option<LsModelOrAlias>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub provider: Option<String>,
    #[serde(default)]
    pub model_url: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub context_window_options: Vec<LsContextWindowOption>,
    #[serde(default)]
    pub quota_info: Option<LsModelQuotaInfo>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(skip)]
    pub in_client_configs: bool,
}

impl LsModelConfig {
    /// Returns the effective remaining quota fraction in `[0.0, 1.0]` for built-in
    /// Antigravity models, ignoring synthetic `1.0` values injected on proxy/companion
    /// models (`gemini-api://*` or `companion/*`).
    ///
    /// Proto3 JSON omits default `0.0` floats, so when `resetTime` is present with
    /// `remainingFraction` omitted, returns `Some(0.0)`.
    pub fn effective_quota_fraction(&self) -> Option<f64> {
        let is_proxy_url = self
            .model_url
            .as_deref()
            .map(str::trim)
            .is_some_and(|u| u.starts_with("gemini-api://"));
        let is_companion_id = self
            .model_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|id| id.starts_with("companion/"));
        let is_companion_alias_model = self
            .model_or_alias
            .as_ref()
            .and_then(|m| m.model.as_deref())
            .map(str::trim)
            .is_some_and(|m| m.starts_with("companion/"));
        if is_proxy_url || is_companion_id || is_companion_alias_model {
            return None;
        }
        let qi = self.quota_info.as_ref()?;
        if let Some(fraction) = qi.remaining_fraction.filter(|f| f.is_finite()) {
            Some(fraction.clamp(0.0, 1.0))
        } else if qi.reset_time.is_some() {
            Some(0.0)
        } else {
            None
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetCascadeModelConfigDataResponse {
    #[serde(default)]
    client_model_configs: Vec<LsModelConfig>,
    #[serde(default)]
    cached_cascade_model_configs: Vec<LsModelConfig>,
    #[serde(default)]
    battle_mode_model_configs: Vec<LsModelConfig>,
}

/// Strictly allowlisted 3-way attribution fingerprint from `ModelUsageStats.response_header`.
///
/// Captures ONLY `sessionID`, `sessionId`, and `responseId` — all other response headers are
/// discarded during deserialization without heap allocation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct LsResponseHeaderFingerprint {
    #[serde(default, rename = "sessionID")]
    pub session_id_upper: Option<String>,
    #[serde(default, rename = "sessionId")]
    pub session_id_lower: Option<String>,
    #[serde(default, rename = "responseId")]
    pub response_id: Option<String>,
}

impl LsResponseHeaderFingerprint {
    /// True when `sessionID` (capital `ID`) is present and non-empty (`CodeAssistClient` built-in).
    pub fn has_builtin_session_id(&self) -> bool {
        self.session_id_upper
            .as_deref()
            .is_some_and(|s| !s.is_empty())
    }

    /// True when `sessionId` (lowercase `d`) is present and non-empty (`genaisdk` direct AI Studio).
    pub fn has_direct_session_id(&self) -> bool {
        self.session_id_lower
            .as_deref()
            .is_some_and(|s| !s.is_empty())
    }

    /// True when `responseId` is present and non-empty in the response header map.
    pub fn has_response_id(&self) -> bool {
        self.response_id.as_deref().is_some_and(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsModelUsage {
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_u64_from_str_or_num")]
    pub input_tokens: u64,
    #[serde(default, deserialize_with = "deserialize_u64_from_str_or_num")]
    pub output_tokens: u64,
    #[serde(default, deserialize_with = "deserialize_u64_from_str_or_num")]
    pub cache_read_tokens: u64,
    #[serde(default, deserialize_with = "deserialize_u64_from_str_or_num")]
    pub cache_write_tokens: u64,
    #[serde(default, deserialize_with = "deserialize_u64_from_str_or_num")]
    pub response_output_tokens: u64,
    #[serde(default, deserialize_with = "deserialize_u64_from_str_or_num")]
    pub thinking_output_tokens: u64,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub api_provider: Option<String>,
    #[serde(default)]
    pub response_id: Option<String>,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub provider_assigned_message_id: Option<String>,
    #[serde(default)]
    pub response_header: Option<LsResponseHeaderFingerprint>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsRetryInfo {
    #[serde(default)]
    pub usage: Option<LsModelUsage>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub retry_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsModelInfo {
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub model_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub api_provider: Option<String>,
    #[serde(default)]
    pub model_name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub vertex_model_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub model_provider: Option<String>,
    #[serde(default)]
    pub model_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsStepMetadata {
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub viewable_at: Option<String>,
    #[serde(default)]
    pub finished_generating_at: Option<String>,
    #[serde(default)]
    pub completed_at: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub generator_model: Option<String>,
    #[serde(default)]
    pub model_usage: Option<LsModelUsage>,
    #[serde(default)]
    pub retry_infos: Vec<LsRetryInfo>,
    #[serde(default)]
    pub model_info: Option<LsModelInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsTrajectoryStep {
    #[serde(
        default,
        rename = "type",
        alias = "stepType",
        deserialize_with = "deserialize_opt_string_or_i64"
    )]
    pub step_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub status: Option<String>,
    #[serde(default)]
    pub metadata: Option<LsStepMetadata>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GetCascadeTrajectoryStepsRequest<'a> {
    cascade_id: &'a str,
    step_offset: u32,
    trajectory_verbosity: u32,
    disable_rehydration: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetCascadeTrajectoryStepsResponse {
    #[serde(default)]
    steps: Vec<LsTrajectoryStep>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsTrajectoryMetadata {
    #[serde(default)]
    pub parent_conversation_id: Option<String>,
    #[serde(default)]
    pub root_conversation_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_i32_from_str_or_num")]
    pub nesting_depth: i32,
    #[serde(default)]
    pub project_id: Option<String>,
}

/// Strictly allowlisted repository metadata on `LsWorkspace` (`computedName` only;
/// omits `gitOriginUrl` per S2 so embedded URL credentials are never read or logged).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsWorkspaceRepository {
    #[serde(default)]
    pub computed_name: Option<String>,
}

/// Strictly allowlisted workspace entry on `CascadeTrajectorySummary` (URIs and
/// allowlisted repository `computedName` only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsWorkspace {
    #[serde(default)]
    pub workspace_folder_absolute_uri: Option<String>,
    #[serde(default)]
    pub git_root_absolute_uri: Option<String>,
    #[serde(default)]
    pub repository: Option<LsWorkspaceRepository>,
}

/// Strictly allowlisted `CascadeTrajectorySummary` DTO (omits `summary` prompt text;
/// retains only workspace URIs on `workspaces`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsTrajectorySummary {
    #[serde(default)]
    pub trajectory_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub trajectory_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_u32_from_str_or_num")]
    pub step_count: u32,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub source: Option<String>,
    #[serde(default)]
    pub created_time: Option<String>,
    #[serde(default)]
    pub last_modified_time: Option<String>,
    #[serde(default)]
    pub trajectory_metadata: Option<LsTrajectoryMetadata>,
    #[serde(default)]
    pub workspaces: Vec<LsWorkspace>,
}

/// Strict allowlist DTO for `ContextWindowMetadata` inside generator metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsContextWindowMetadata {
    #[serde(default, deserialize_with = "deserialize_u64_from_str_or_num")]
    pub max_context_tokens: u64,
}

/// Strict allowlist DTO for `ChatStartMetadata` inside generator metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsChatStartMetadata {
    #[serde(default)]
    pub context_window_metadata: Option<LsContextWindowMetadata>,
}

/// Strict allowlist DTO for `ChatModelMetadata` inside generator metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsChatModelMetadata {
    #[serde(default, deserialize_with = "deserialize_opt_string_or_i64")]
    pub model: Option<String>,
    #[serde(default)]
    pub usage: Option<LsModelUsage>,
    #[serde(default)]
    pub response_model: Option<String>,
    #[serde(default)]
    pub model_display_name: Option<String>,
    #[serde(default)]
    pub chat_start_metadata: Option<LsChatStartMetadata>,
}

/// Strict allowlist DTO for a single `GeneratorMetadata` entry returned by
/// `GetCascadeTrajectoryGeneratorMetadata`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsGeneratorMetadata {
    #[serde(default)]
    pub chat_model: Option<LsChatModelMetadata>,
    #[serde(default, deserialize_with = "deserialize_vec_u32_from_str_or_num")]
    pub step_indices: Vec<u32>,
}

impl LsGeneratorMetadata {
    /// Returns the authoritative compaction window (`maxContextTokens`) when present and `> 0`.
    pub fn max_context_tokens(&self) -> Option<u64> {
        self.chat_model
            .as_ref()
            .and_then(|chat_model| chat_model.chat_start_metadata.as_ref())
            .and_then(|start| start.context_window_metadata.as_ref())
            .map(|window| window.max_context_tokens)
            .filter(|&tokens| tokens > 0)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GetCascadeTrajectoryGeneratorMetadataRequest<'a> {
    cascade_id: &'a str,
    generator_metadata_offset: u32,
    include_messages: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetCascadeTrajectoryGeneratorMetadataResponse {
    #[serde(default)]
    generator_metadata: Vec<LsGeneratorMetadata>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GetAllCascadeTrajectoriesRequest {
    exclude_subtrajectories: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetAllCascadeTrajectoriesResponse {
    #[serde(default)]
    trajectory_summaries: HashMap<String, LsTrajectorySummary>,
}

/// Decoded `JetboxSubscribeToSummariesResponse` frame.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsSummaryDelta {
    #[serde(default)]
    pub updates: HashMap<String, LsTrajectorySummary>,
    #[serde(default)]
    pub deletes: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ConnectEndStream {
    #[serde(default)]
    error: Option<ConnectEndStreamError>,
}

/// Allowlisted `GetUserStatusResponse.userStatus` (drops `cascadeModelConfigData`, names, URIs).
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsUserStatus {
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub user_tier: Option<LsUserTier>,
    #[serde(default)]
    pub plan_status: Option<LsPlanStatus>,
}

impl fmt::Debug for LsUserStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LsUserStatus")
            .field("email", &self.email.as_ref().map(|_| "<redacted>"))
            .field("user_tier", &self.user_tier)
            .field("plan_status", &self.plan_status)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsUserTier {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsPlanStatus {
    #[serde(default)]
    pub plan_info: Option<LsPlanInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsPlanInfo {
    #[serde(default)]
    pub teams_tier: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetUserStatusResponse {
    #[serde(default)]
    user_status: Option<LsUserStatus>,
}

/// Allowlisted `RetrieveUserQuotaSummaryResponse.response`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsUserQuotaSummary {
    #[serde(default)]
    pub groups: Vec<LsQuotaGroup>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsQuotaGroup {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub buckets: Vec<LsQuotaBucket>,
}

/// One quota bucket. proto3 JSON omits default values, so a missing `remainingFraction`
/// is `0.0` (exhausted) and a missing `disabled` is `false`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsQuotaBucket {
    #[serde(default)]
    pub window: Option<String>,
    #[serde(default)]
    pub remaining_fraction: f64,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub reset_time: Option<String>,
}

impl LsQuotaBucket {
    /// Parses the RFC 3339 `resetTime` into Unix epoch milliseconds.
    pub fn reset_time_ms(&self) -> Option<u64> {
        let raw = self.reset_time.as_deref()?.trim();
        let parsed = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
        u64::try_from(parsed.timestamp_millis()).ok()
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetrieveUserQuotaSummaryResponse {
    #[serde(default)]
    response: Option<LsUserQuotaSummary>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GetAvailableModelsRequest {
    force_refresh: bool,
}

/// Empty allowlist DTO for `GetAvailableModelsResponse` (C1/S9: discards all payload fields).
#[derive(Debug, Default, Deserialize)]
struct GetAvailableModelsResponse {}

#[derive(Debug, Default, Deserialize)]
struct ConnectEndStreamError {
    #[serde(default)]
    code: Option<String>,
}

// ---------------------------------------------------------------------------
// Loopback-Only Antigravity LS RPC Client
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct LsClient {
    endpoint: LsEndpoint,
    token: CsrfToken,
    unary_client: reqwest::Client,
    stream_client: reqwest::Client,
    resolved_family: Arc<AtomicU8>,
}

impl fmt::Debug for LsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LsClient")
            .field("endpoint", &self.endpoint)
            .field("token", &self.token)
            .field("resolved_family", &self.resolved_family_host())
            .finish_non_exhaustive()
    }
}

impl LsClient {
    /// Builds a loopback-hardened Antigravity LS client using the default timeouts
    /// (2s connect timeout, 5s unary request timeout, unlimited streaming lifetime).
    pub fn new(endpoint: LsEndpoint, token: CsrfToken) -> Result<Self, LsError> {
        Self::with_timeouts(
            endpoint,
            token,
            DEFAULT_LS_CONNECT_TIMEOUT,
            DEFAULT_LS_UNARY_TIMEOUT,
        )
    }

    /// Builds a loopback-hardened Antigravity LS client with custom connect and unary timeouts.
    pub fn with_timeouts(
        endpoint: LsEndpoint,
        token: CsrfToken,
        connect_timeout: Duration,
        unary_timeout: Duration,
    ) -> Result<Self, LsError> {
        let unary_client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(connect_timeout)
            .timeout(unary_timeout)
            .user_agent(OUTBOUND_USER_AGENT)
            .build()
            .map_err(|_| LsError::ClientBuild)?;

        let stream_client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(connect_timeout)
            .user_agent(OUTBOUND_USER_AGENT)
            .build()
            .map_err(|_| LsError::ClientBuild)?;

        let initial_family = match endpoint.host() {
            LsHost::Ipv4 => FAMILY_IPV4,
            LsHost::Ipv6 => FAMILY_IPV6,
            LsHost::Localhost => FAMILY_UNRESOLVED,
        };

        Ok(Self {
            endpoint,
            token,
            unary_client,
            stream_client,
            resolved_family: Arc::new(AtomicU8::new(initial_family)),
        })
    }

    /// Constructs an `LsClient` from `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN`.
    ///
    /// Returns `Ok(None)` cleanly when either environment variable is absent or empty
    /// (e.g., standalone `agy` CLI or detached `:24141` daemon).
    pub fn from_env() -> Result<Option<Self>, LsError> {
        let raw_addr = std::env::var(ANTIGRAVITY_LS_ADDRESS_ENV_VAR).ok();
        let raw_token = std::env::var(ANTIGRAVITY_CSRF_TOKEN_ENV_VAR).ok();
        Self::from_env_values(raw_addr.as_deref(), raw_token.as_deref())
    }

    /// Pure helper mirroring [`Self::from_env`] for hermetic testing without mutating process env.
    pub fn from_env_values(
        address: Option<&str>,
        token: Option<&str>,
    ) -> Result<Option<Self>, LsError> {
        let (Some(raw_addr), Some(raw_token)) = (address, token) else {
            return Ok(None);
        };
        if raw_addr.is_empty() || raw_token.is_empty() {
            return Ok(None);
        }

        let endpoint = LsEndpoint::parse(raw_addr).map_err(|err| match err {
            CoreError::InvalidLsEndpoint { reason } => LsError::InvalidEndpoint(reason),
            other => LsError::InvalidEndpoint(other.to_string()),
        })?;
        let csrf_token = CsrfToken::parse(raw_token).map_err(|_| LsError::InvalidToken)?;
        Self::new(endpoint, csrf_token).map(Some)
    }

    pub fn endpoint(&self) -> &LsEndpoint {
        &self.endpoint
    }

    /// Returns the latched literal loopback IP family (`Ipv4` or `Ipv6`), or `None` if an
    /// `LsHost::Localhost` endpoint has not yet completed a request.
    pub fn resolved_family_host(&self) -> Option<LsHost> {
        match self.resolved_family.load(Ordering::Acquire) {
            FAMILY_IPV4 => Some(LsHost::Ipv4),
            FAMILY_IPV6 => Some(LsHost::Ipv6),
            _ => None,
        }
    }

    pub async fn get_cascade_model_config_data(&self) -> Result<Vec<LsModelConfig>, LsError> {
        let resp: GetCascadeModelConfigDataResponse = self
            .post_unary_json(
                "GetCascadeModelConfigData",
                RPC_GET_CASCADE_MODEL_CONFIG_DATA,
                b"{}".to_vec(),
                MAX_LS_MODEL_CONFIG_BYTES,
            )
            .await?;
        let total_cap = resp
            .client_model_configs
            .len()
            .saturating_add(resp.cached_cascade_model_configs.len())
            .saturating_add(resp.battle_mode_model_configs.len());
        let mut merged: Vec<LsModelConfig> = Vec::with_capacity(total_cap);
        let mut key_to_idx: HashMap<String, usize> = HashMap::with_capacity(total_cap);
        let normalize_key = |raw: &str| {
            let trimmed = raw.trim();
            companion_core::normalize_placeholder_enum_key(trimmed)
                .unwrap_or_else(|| trimmed.to_string())
        };
        let mut push_or_merge = |configs: Vec<LsModelConfig>, from_client: bool| {
            for mut cfg in configs {
                cfg.in_client_configs = from_client;
                let model_key = cfg
                    .model_or_alias
                    .as_ref()
                    .and_then(|m| m.model.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(normalize_key);
                let alias_key = cfg
                    .model_or_alias
                    .as_ref()
                    .and_then(|m| m.alias.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(normalize_key);
                let existing_idx = if let Some(ref k) = model_key {
                    key_to_idx.get(k).copied()
                } else {
                    alias_key
                        .as_deref()
                        .and_then(|k| key_to_idx.get(k).copied())
                };
                if let Some(idx) = existing_idx {
                    merge_ls_model_config(&mut merged[idx], cfg);
                    if let Some(k) = model_key {
                        key_to_idx.entry(k).or_insert(idx);
                    }
                    if let Some(k) = alias_key {
                        key_to_idx.entry(k).or_insert(idx);
                    }
                } else {
                    let idx = merged.len();
                    if let Some(k) = model_key {
                        key_to_idx.entry(k).or_insert(idx);
                    }
                    if let Some(k) = alias_key {
                        key_to_idx.entry(k).or_insert(idx);
                    }
                    merged.push(cfg);
                }
            }
        };
        // clientModelConfigs takes precedence over cached and battle-mode configs,
        // while backfilling any missing/empty fields from lower-precedence sections.
        push_or_merge(resp.client_model_configs, true);
        push_or_merge(resp.cached_cascade_model_configs, false);
        push_or_merge(resp.battle_mode_model_configs, false);
        Ok(merged)
    }

    pub async fn get_cascade_trajectory_steps(
        &self,
        cascade_id: &str,
        step_offset: u32,
    ) -> Result<Vec<LsTrajectoryStep>, LsError> {
        let req_body = serde_json::to_vec(&GetCascadeTrajectoryStepsRequest {
            cascade_id,
            step_offset,
            trajectory_verbosity: TRAJECTORY_VERBOSITY_PROD_UI,
            disable_rehydration: true,
        })
        .map_err(|_| LsError::InvalidJson {
            rpc: "GetCascadeTrajectorySteps",
        })?;

        let resp: GetCascadeTrajectoryStepsResponse = self
            .post_unary_json(
                "GetCascadeTrajectorySteps",
                RPC_GET_CASCADE_TRAJECTORY_STEPS,
                req_body,
                MAX_LS_RESPONSE_BYTES,
            )
            .await?;
        Ok(resp.steps)
    }

    pub async fn get_cascade_trajectory_generator_metadata(
        &self,
        cascade_id: &str,
        generator_metadata_offset: u32,
    ) -> Result<Vec<LsGeneratorMetadata>, LsError> {
        let req_body = serde_json::to_vec(&GetCascadeTrajectoryGeneratorMetadataRequest {
            cascade_id,
            generator_metadata_offset,
            include_messages: false,
        })
        .map_err(|_| LsError::InvalidJson {
            rpc: "GetCascadeTrajectoryGeneratorMetadata",
        })?;

        let resp: GetCascadeTrajectoryGeneratorMetadataResponse = self
            .post_unary_json(
                "GetCascadeTrajectoryGeneratorMetadata",
                RPC_GET_CASCADE_TRAJECTORY_GENERATOR_METADATA,
                req_body,
                MAX_LS_RESPONSE_BYTES,
            )
            .await?;
        Ok(resp.generator_metadata)
    }

    pub async fn get_all_cascade_trajectories(
        &self,
        exclude_subtrajectories: bool,
    ) -> Result<HashMap<String, LsTrajectorySummary>, LsError> {
        let req_body = serde_json::to_vec(&GetAllCascadeTrajectoriesRequest {
            exclude_subtrajectories,
        })
        .map_err(|_| LsError::InvalidJson {
            rpc: "GetAllCascadeTrajectories",
        })?;

        let resp: GetAllCascadeTrajectoriesResponse = self
            .post_unary_json(
                "GetAllCascadeTrajectories",
                RPC_GET_ALL_CASCADE_TRAJECTORIES,
                req_body,
                MAX_LS_RESPONSE_BYTES,
            )
            .await?;
        Ok(resp.trajectory_summaries)
    }

    /// Fetches the signed-in account's tier and plan (allowlisted; the full response also
    /// embeds `cascadeModelConfigData`, hence the larger size cap).
    pub async fn get_user_status(&self) -> Result<LsUserStatus, LsError> {
        let resp: GetUserStatusResponse = self
            .post_unary_json(
                "GetUserStatus",
                RPC_GET_USER_STATUS,
                b"{}".to_vec(),
                MAX_LS_RESPONSE_BYTES,
            )
            .await?;
        Ok(resp.user_status.unwrap_or_default())
    }

    /// Fetches the consumer subscription quota buckets (empty for organization accounts).
    pub async fn retrieve_user_quota_summary(&self) -> Result<LsUserQuotaSummary, LsError> {
        let resp: RetrieveUserQuotaSummaryResponse = self
            .post_unary_json(
                "RetrieveUserQuotaSummary",
                RPC_RETRIEVE_USER_QUOTA_SUMMARY,
                b"{}".to_vec(),
                MAX_LS_MODEL_CONFIG_BYTES,
            )
            .await?;
        Ok(resp.response.unwrap_or_default())
    }

    /// Force-warms Antigravity `language_server`'s model catalog cache so a quick webview reload
    /// picks up newly saved provider/model changes without waiting for the 5-minute poll interval.
    ///
    /// Deserializes into an empty struct `{}` per C1/S9 so no catalog or user payload is retained.
    pub async fn refresh_available_models(&self) -> Result<(), LsError> {
        let req_body = serde_json::to_vec(&GetAvailableModelsRequest {
            force_refresh: true,
        })
        .map_err(|_| LsError::InvalidJson {
            rpc: "GetAvailableModels",
        })?;

        let _: GetAvailableModelsResponse = self
            .post_unary_json(
                "GetAvailableModels",
                RPC_GET_AVAILABLE_MODELS,
                req_body,
                MAX_LS_RESPONSE_BYTES,
            )
            .await?;
        Ok(())
    }

    pub async fn subscribe_to_summaries(&self) -> Result<LsSummaryStream, LsError> {
        let rpc = "JetboxSubscribeToSummaries";
        let mut headers = self.build_common_headers()?;
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/connect+json"),
        );
        headers.insert(
            HeaderName::from_static(HEADER_CONNECT_ACCEPT_ENCODING),
            HeaderValue::from_static("identity"),
        );

        let resp = self
            .send_with_loopback_latch(
                &self.stream_client,
                rpc,
                RPC_JETBOX_SUBSCRIBE_TO_SUMMARIES,
                headers,
                CONNECT_STREAM_EMPTY_JSON_ENVELOPE.to_vec(),
            )
            .await?;
        validate_ls_response_headers(rpc, &resp)?;

        Ok(LsSummaryStream {
            resp,
            buf: BytesMut::new(),
            eof: false,
            rpc,
        })
    }

    fn build_common_headers(&self) -> Result<HeaderMap, LsError> {
        let mut headers = HeaderMap::with_capacity(6);
        let mut csrf_val =
            HeaderValue::from_str(self.token.expose()).map_err(|_| LsError::InvalidToken)?;
        csrf_val.set_sensitive(true);
        headers.insert(
            HeaderName::from_static(HEADER_ANTIGRAVITY_CSRF_TOKEN),
            csrf_val.clone(),
        );
        headers.insert(HeaderName::from_static(HEADER_CODEIUM_CSRF_TOKEN), csrf_val);
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        headers.insert(
            HeaderName::from_static(HEADER_CONNECT_PROTOCOL_VERSION),
            HeaderValue::from_static("1"),
        );
        Ok(headers)
    }

    async fn send_with_loopback_latch(
        &self,
        client: &reqwest::Client,
        rpc: &'static str,
        path: &str,
        headers: HeaderMap,
        body: Vec<u8>,
    ) -> Result<reqwest::Response, LsError> {
        match self.resolved_family.load(Ordering::Acquire) {
            FAMILY_IPV4 => {
                let url = self.endpoint.ipv4_url(path);
                client
                    .post(&url)
                    .headers(headers)
                    .body(body)
                    .send()
                    .await
                    .map_err(|err| sanitize_ls_transport_error(rpc, &err))
            }
            FAMILY_IPV6 => {
                let url = self.endpoint.ipv6_url(path);
                client
                    .post(&url)
                    .headers(headers)
                    .body(body)
                    .send()
                    .await
                    .map_err(|err| sanitize_ls_transport_error(rpc, &err))
            }
            _ => {
                let ipv4_url = self.endpoint.ipv4_url(path);
                match client
                    .post(&ipv4_url)
                    .headers(headers.clone())
                    .body(body.clone())
                    .send()
                    .await
                {
                    Ok(resp) => {
                        self.resolved_family.store(FAMILY_IPV4, Ordering::Release);
                        Ok(resp)
                    }
                    Err(err) if err.is_connect() => {
                        let ipv6_url = self.endpoint.ipv6_url(path);
                        let resp = client
                            .post(&ipv6_url)
                            .headers(headers)
                            .body(body)
                            .send()
                            .await
                            .map_err(|retry_err| sanitize_ls_transport_error(rpc, &retry_err))?;
                        self.resolved_family.store(FAMILY_IPV6, Ordering::Release);
                        Ok(resp)
                    }
                    Err(err) => Err(sanitize_ls_transport_error(rpc, &err)),
                }
            }
        }
    }

    async fn post_unary_json<T: DeserializeOwned>(
        &self,
        rpc: &'static str,
        path: &str,
        body: Vec<u8>,
        max_bytes: usize,
    ) -> Result<T, LsError> {
        let mut headers = self.build_common_headers()?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let mut resp = self
            .send_with_loopback_latch(&self.unary_client, rpc, path, headers, body)
            .await?;
        validate_ls_response_headers(rpc, &resp)?;

        if resp
            .content_length()
            .is_some_and(|len| len > max_bytes as u64)
        {
            return Err(LsError::ResponseTooLarge { rpc, max_bytes });
        }

        let mut buf = Vec::new();
        let mut total_bytes: usize = 0;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|err| sanitize_ls_transport_error(rpc, &err))?
        {
            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > max_bytes {
                return Err(LsError::ResponseTooLarge { rpc, max_bytes });
            }
            buf.extend_from_slice(&chunk);
        }

        serde_json::from_slice::<T>(&buf).map_err(|_| LsError::InvalidJson { rpc })
    }
}

fn is_unresolved_placeholder_model_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed.starts_with("MODEL_PLACEHOLDER_")
        || trimmed.bytes().all(|b| b.is_ascii_digit())
}

fn is_missing_model_provider(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed == "0"
        || trimmed.eq_ignore_ascii_case("MODEL_PROVIDER_UNSPECIFIED")
}

fn merge_non_empty_opt_string(target: &mut Option<String>, fallback: Option<String>) {
    if target.as_deref().is_none_or(|s| s.trim().is_empty())
        && let Some(fb) = fallback
        && !fb.trim().is_empty()
    {
        *target = Some(fb);
    }
}

fn merge_ls_model_config(existing: &mut LsModelConfig, fallback: LsModelConfig) {
    merge_non_empty_opt_string(&mut existing.label, fallback.label);
    match (&mut existing.model_or_alias, fallback.model_or_alias) {
        (None, Some(fb)) => existing.model_or_alias = Some(fb),
        (Some(acc), Some(fb)) => {
            merge_non_empty_opt_string(&mut acc.model, fb.model);
            merge_non_empty_opt_string(&mut acc.alias, fb.alias);
        }
        _ => {}
    }
    if existing
        .provider
        .as_deref()
        .is_none_or(is_missing_model_provider)
        && let Some(fb) = fallback.provider
        && !is_missing_model_provider(&fb)
    {
        existing.provider = Some(fb);
    }
    merge_non_empty_opt_string(&mut existing.model_url, fallback.model_url);

    let existing_has_real_id = existing
        .model_id
        .as_deref()
        .is_some_and(|s| !is_unresolved_placeholder_model_id(s));
    if !existing_has_real_id {
        if let Some(ref fb_id) = fallback.model_id
            && !is_unresolved_placeholder_model_id(fb_id)
        {
            existing.model_id = Some(fb_id.clone());
        } else {
            merge_non_empty_opt_string(&mut existing.model_id, fallback.model_id);
        }
    }

    if existing.context_window_options.is_empty() && !fallback.context_window_options.is_empty() {
        existing.context_window_options = fallback.context_window_options;
    }

    if existing.quota_info.is_none() {
        existing.quota_info = fallback.quota_info;
    }

    existing.disabled |= fallback.disabled;
    existing.in_client_configs |= fallback.in_client_configs;
}

/// Incremental Connect HTTP/1.1 (`application/connect+json`) 5-byte envelope frame stream for
/// `JetboxSubscribeToSummaries`.
pub struct LsSummaryStream {
    resp: reqwest::Response,
    buf: BytesMut,
    eof: bool,
    rpc: &'static str,
}

impl fmt::Debug for LsSummaryStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LsSummaryStream")
            .field("rpc", &self.rpc)
            .field("buffered_bytes", &self.buf.len())
            .field("eof", &self.eof)
            .finish_non_exhaustive()
    }
}

impl LsSummaryStream {
    /// Reads the next decoded `LsSummaryDelta` frame, returning `Ok(None)` on clean EndStream or
    /// clean EOF, and failing closed on compression flags, oversized frames, or Connect errors.
    pub async fn next_delta(&mut self) -> Result<Option<LsSummaryDelta>, LsError> {
        if self.eof {
            return Ok(None);
        }

        loop {
            if self.buf.len() >= CONNECT_ENVELOPE_HEADER_BYTES {
                let flags = self.buf[0];
                let frame_len =
                    u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]])
                        as usize;

                if (flags & CONNECT_FLAG_COMPRESSED) != 0 {
                    self.eof = true;
                    return Err(LsError::UnsupportedCompression { rpc: self.rpc });
                }
                if frame_len > MAX_LS_RESPONSE_BYTES {
                    self.eof = true;
                    return Err(LsError::ResponseTooLarge {
                        rpc: self.rpc,
                        max_bytes: MAX_LS_RESPONSE_BYTES,
                    });
                }
                if (flags & !CONNECT_FLAG_END_STREAM) != 0 {
                    self.eof = true;
                    return Err(LsError::InvalidFrame { rpc: self.rpc });
                }

                let total_frame_bytes = CONNECT_ENVELOPE_HEADER_BYTES + frame_len;
                if self.buf.len() >= total_frame_bytes {
                    self.buf.advance(CONNECT_ENVELOPE_HEADER_BYTES);
                    let payload = self.buf.split_to(frame_len);

                    if (flags & CONNECT_FLAG_END_STREAM) != 0 {
                        self.eof = true;
                        let end: ConnectEndStream = serde_json::from_slice(&payload)
                            .map_err(|_| LsError::InvalidJson { rpc: self.rpc })?;
                        if let Some(err) = end.error {
                            return Err(map_connect_end_stream_error(
                                self.rpc,
                                err.code.as_deref(),
                            ));
                        }
                        return Ok(None);
                    }

                    let delta: LsSummaryDelta = serde_json::from_slice(&payload)
                        .map_err(|_| LsError::InvalidJson { rpc: self.rpc })?;
                    return Ok(Some(delta));
                }
            }

            match self.resp.chunk().await {
                Ok(Some(chunk)) => {
                    self.buf.extend_from_slice(&chunk);
                }
                Ok(None) => {
                    self.eof = true;
                    if self.buf.is_empty() {
                        return Ok(None);
                    }
                    return Err(LsError::InvalidFrame { rpc: self.rpc });
                }
                Err(err) => {
                    self.eof = true;
                    return Err(sanitize_ls_transport_error(self.rpc, &err));
                }
            }
        }
    }
}

fn validate_ls_response_headers(
    rpc: &'static str,
    resp: &reqwest::Response,
) -> Result<(), LsError> {
    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(LsError::Unauthenticated { rpc });
    }
    if status == reqwest::StatusCode::FORBIDDEN {
        return Err(LsError::PermissionDenied { rpc });
    }
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::NOT_IMPLEMENTED {
        return Err(LsError::Unimplemented { rpc });
    }
    if status.is_redirection() {
        return Err(LsError::Redirect { rpc });
    }
    if status != reqwest::StatusCode::OK {
        return Err(LsError::HttpStatus {
            rpc,
            status: status.as_u16(),
        });
    }

    for header_name in [
        CONTENT_ENCODING,
        HeaderName::from_static(HEADER_CONNECT_CONTENT_ENCODING),
    ] {
        for value in resp.headers().get_all(&header_name) {
            let Ok(raw) = value.to_str() else {
                return Err(LsError::UnsupportedCompression { rpc });
            };
            for token in raw.split(',') {
                let cleaned = token.trim();
                if !cleaned.is_empty() && !cleaned.eq_ignore_ascii_case("identity") {
                    return Err(LsError::UnsupportedCompression { rpc });
                }
            }
        }
    }

    Ok(())
}

fn map_connect_end_stream_error(rpc: &'static str, raw_code: Option<&str>) -> LsError {
    let sanitized: String = raw_code
        .unwrap_or("unknown")
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(48)
        .collect();
    let lower = sanitized.to_ascii_lowercase();
    match lower.as_str() {
        "unauthenticated" => LsError::Unauthenticated { rpc },
        "permission_denied" => LsError::PermissionDenied { rpc },
        "unimplemented" => LsError::Unimplemented { rpc },
        "" => LsError::ConnectError {
            rpc,
            code: "unknown".to_string(),
        },
        _ => LsError::ConnectError { rpc, code: lower },
    }
}

fn sanitize_ls_transport_error(rpc: &'static str, err: &reqwest::Error) -> LsError {
    if err.is_timeout() {
        LsError::Timeout { rpc }
    } else if err.is_connect() {
        LsError::Connect { rpc }
    } else if err.is_redirect() {
        LsError::Redirect { rpc }
    } else {
        LsError::Transport { rpc }
    }
}

#[cfg(test)]
mod tests;
