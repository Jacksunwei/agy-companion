use bytes::Bytes;
use companion_core::CoreError;
use companion_providers::ByteStream;
use http::StatusCode;
use http::header::HeaderMap;
use thiserror::Error;

mod catalog;
mod client;
mod custom_openai_meta;
pub(crate) mod icons;
mod metadata;
mod ollama_local_meta;
mod openrouter_meta;
mod routing;
mod slots;

#[cfg(test)]
mod tests;

pub use catalog::{
    merge_available_models, merge_available_models_all_providers,
    merge_available_models_multi_provider, merge_available_models_with_codex_compaction,
    merge_available_models_with_custom_endpoints, merge_available_models_with_ollama_local,
    merge_available_models_with_opencode_go, merge_available_models_with_opencode_go_and_metadata,
    merge_available_models_with_openrouter, merge_available_models_with_openrouter_and_metadata,
    pretty_model_name,
};
pub use client::CloudCodeClient;
pub(crate) use routing::is_uncompressed_content_encoding;
pub use routing::{is_cloudcode_path, validate_cloudcode_path};

pub const MAX_CLOUDCODE_CATALOG_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum CloudCodeError {
    #[error("invalid cloudcode upstream URL: {0}")]
    InvalidConfig(#[from] CoreError),
    #[error("invalid cloudcode request path: {0}")]
    InvalidPath(String),
    #[error("cloudcode upstream request failed: {0}")]
    Upstream(String),
    #[error("cloudcode upstream response exceeded {MAX_CLOUDCODE_CATALOG_BYTES} bytes")]
    ResponseTooLarge,
}

pub struct CloudCodeStreamResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub response_is_uncompressed: bool,
    pub stream: ByteStream,
}

pub struct CloudCodeBufferedResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub response_is_uncompressed: bool,
    pub body: Bytes,
}
