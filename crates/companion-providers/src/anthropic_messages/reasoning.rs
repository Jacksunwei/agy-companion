use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

/// Namespaced prefix identifying serialized Anthropic `thinking` / `redacted_thinking` blocks
/// inside a Gemini `thoughtSignature` envelope for stateless multi-turn round-tripping.
pub const ANTHROPIC_THOUGHT_SIGNATURE_PREFIX: &str = "agyc:anthropic:v1:";

/// Maximum encoded byte length of an Anthropic `thoughtSignature` (OOM guard, `512 KiB`).
pub const MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES: usize = 512 * 1024;

/// Maximum number of `thinking` / `redacted_thinking` blocks retained per signature/turn.
pub const MAX_ANTHROPIC_THINKING_BLOCKS: usize = 64;

/// Maximum raw JSON payload bytes accumulated inside [`AnthropicThinkingAccumulator`] before
/// capping further buffering (kept under `512 KiB` after base64 overhead).
pub(crate) const MAX_RAW_ACCUMULATED_BYTES: usize = 380 * 1024;

/// Strictly typed Anthropic reasoning block carried inside `thoughtSignature`.
///
/// `deny_unknown_fields` prevents injection of extraneous attributes (e.g. `cache_control`)
/// on client-returned `thoughtSignature` payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum AnthropicThinkingBlock {
    #[serde(rename = "thinking")]
    Thinking { thinking: String, signature: String },
    #[serde(rename = "redacted_thinking")]
    RedactedThinking { data: String },
}

impl AnthropicThinkingBlock {
    pub(crate) fn is_valid(&self) -> bool {
        match self {
            Self::Thinking { signature, .. } => !signature.is_empty(),
            Self::RedactedThinking { data } => !data.is_empty(),
        }
    }

    pub(crate) fn to_json_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

pub(crate) fn decode_base64_tolerant(input: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(input)
        .or_else(|_| STANDARD_NO_PAD.decode(input))
        .or_else(|_| URL_SAFE.decode(input))
        .or_else(|_| URL_SAFE_NO_PAD.decode(input))
        .ok()
}

/// Encodes validated Anthropic thinking blocks as standard base64(`"<prefix><json>"`) so Go
/// `protojson` `bytes thought_signature` decoders accept and round-trip it cleanly.
///
/// Returns `None` if `blocks` is empty or the resulting signature exceeds
/// [`MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES`].
pub fn encode_anthropic_thinking_signature(
    prefix: &str,
    blocks: &[AnthropicThinkingBlock],
) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let valid: Vec<&AnthropicThinkingBlock> = blocks
        .iter()
        .filter(|b| b.is_valid())
        .take(MAX_ANTHROPIC_THINKING_BLOCKS)
        .collect();
    if valid.is_empty() {
        return None;
    }

    let json_bytes = serde_json::to_vec(&valid).ok()?;
    let raw_len = prefix.len().saturating_add(json_bytes.len());
    let encoded_len = raw_len.div_ceil(3).saturating_mul(4);
    if encoded_len > MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES {
        tracing::warn!(
            encoded_len,
            max_bytes = MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES,
            "dropping oversized Anthropic thinking signature"
        );
        return None;
    }

    let mut envelope = Vec::with_capacity(raw_len);
    envelope.extend_from_slice(prefix.as_bytes());
    envelope.extend_from_slice(&json_bytes);

    let encoded = STANDARD.encode(&envelope);
    if encoded.len() > MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES {
        tracing::warn!(
            encoded_len = encoded.len(),
            max_bytes = MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES,
            "dropping oversized Anthropic thinking signature"
        );
        return None;
    }
    Some(encoded)
}

/// Decodes a base64-encoded `thoughtSignature` starting with `prefix` into validated
/// [`AnthropicThinkingBlock`] items.
///
/// Checks `sig.len() <= MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES` **before** base64 decoding.
/// Foreign prefixes (`agyc:codex:v1:`, `agyc:ocgo:v1:`, `agyc:chat:v1:`, `agyc:resp:v1:`, Gemini
/// native signatures), unknown JSON fields, or malformed payloads return `None`.
pub fn decode_anthropic_thinking_signature(
    prefix: &str,
    sig: &str,
) -> Option<Vec<AnthropicThinkingBlock>> {
    if prefix.is_empty() || sig.is_empty() {
        return None;
    }
    if sig.len() > MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES {
        tracing::warn!(
            encoded_len = sig.len(),
            max_bytes = MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES,
            "ignoring oversized Anthropic thoughtSignature before decoding"
        );
        return None;
    }

    let envelope = decode_base64_tolerant(sig)?;
    let rest = envelope.strip_prefix(prefix.as_bytes())?;
    let parsed: Vec<AnthropicThinkingBlock> = serde_json::from_slice(rest).ok()?;
    if parsed.is_empty() || parsed.len() > MAX_ANTHROPIC_THINKING_BLOCKS {
        return None;
    }
    if !parsed.iter().all(AnthropicThinkingBlock::is_valid) {
        return None;
    }
    Some(parsed)
}

/// Bounded accumulator for Anthropic `thinking` and `redacted_thinking` blocks across a turn.
///
/// Enforces `380 KiB` raw / `64` block limits; on overflow, drops buffered blocks and suppresses
/// signature emission for the turn while allowing visible `thinking_delta` chunks to keep
/// streaming.
#[derive(Debug, Default)]
pub struct AnthropicThinkingAccumulator {
    blocks: Vec<AnthropicThinkingBlock>,
    raw_bytes: usize,
    overflowed: bool,
}

impl AnthropicThinkingAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    pub fn is_overflowed(&self) -> bool {
        self.overflowed
    }

    /// Returns `true` when `additional_bytes` still fits within the per-turn raw buffer cap.
    pub(crate) fn can_buffer_in_flight(&self, additional_bytes: usize) -> bool {
        !self.overflowed
            && self.blocks.len() < MAX_ANTHROPIC_THINKING_BLOCKS
            && self.raw_bytes.saturating_add(additional_bytes) <= MAX_RAW_ACCUMULATED_BYTES
    }

    pub(crate) fn mark_overflowed(&mut self) {
        self.overflowed = true;
        self.blocks.clear();
        self.raw_bytes = 0;
    }

    /// Appends a finalized thinking block unless empty/invalid or the turn budget overflowed.
    pub fn push_block(&mut self, block: AnthropicThinkingBlock) {
        if self.overflowed || !block.is_valid() {
            return;
        }
        if self.blocks.len() >= MAX_ANTHROPIC_THINKING_BLOCKS {
            self.mark_overflowed();
            return;
        }
        let Ok(serialized) = serde_json::to_vec(&block) else {
            return;
        };
        if self.raw_bytes.saturating_add(serialized.len()) > MAX_RAW_ACCUMULATED_BYTES {
            self.mark_overflowed();
            return;
        }
        self.raw_bytes = self.raw_bytes.saturating_add(serialized.len());
        self.blocks.push(block);
    }

    /// Encodes and drains currently buffered thinking blocks for interleaved emission.
    pub fn drain_signature(&mut self, prefix: &str) -> Option<String> {
        let blocks = std::mem::take(&mut self.blocks);
        self.raw_bytes = 0;
        if self.overflowed || blocks.is_empty() {
            return None;
        }
        encode_anthropic_thinking_signature(prefix, &blocks)
    }
}
