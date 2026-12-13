use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

/// Namespaced prefix identifying serialized Anthropic `thinking` / `redacted_thinking` blocks
/// inside a Gemini `thoughtSignature` envelope for stateless multi-turn round-tripping.
pub const ANTHROPIC_THOUGHT_SIGNATURE_PREFIX: &str = "agyc:anthropic:v1:";

/// Scopes an Anthropic `thoughtSignature` prefix by originating `upstream_model` so multi-turn
/// signatures emitted by one model are never replayed when switching to another model.
///
/// Returns an empty string if either `base_prefix` or `upstream_model` is empty after trimming,
/// ensuring fail-closed encoding/decoding when model identity is missing.
pub fn scope_anthropic_thought_signature_prefix(base_prefix: &str, upstream_model: &str) -> String {
    let base = base_prefix.trim();
    let model = upstream_model.trim();
    if base.is_empty() || model.is_empty() {
        return String::new();
    }
    format!("{base}{model}:")
}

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
/// Returns `None` if `prefix` is empty or `blocks` contains no valid blocks.
pub fn encode_anthropic_thinking_signature(
    prefix: &str,
    blocks: &[AnthropicThinkingBlock],
) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let valid: Vec<&AnthropicThinkingBlock> = blocks.iter().filter(|b| b.is_valid()).collect();
    if valid.is_empty() {
        return None;
    }

    let json_bytes = serde_json::to_vec(&valid).ok()?;
    let mut envelope = Vec::with_capacity(prefix.len().saturating_add(json_bytes.len()));
    envelope.extend_from_slice(prefix.as_bytes());
    envelope.extend_from_slice(&json_bytes);

    Some(STANDARD.encode(&envelope))
}

/// Decodes a base64-encoded `thoughtSignature` starting with `prefix` into validated
/// [`AnthropicThinkingBlock`] items.
///
/// Foreign prefixes (`agyc:codex:v1:`, `agyc:ocgo:v1:`, `agyc:chat:v1:`, `agyc:resp:v1:`, Gemini
/// native signatures), unknown JSON fields, or malformed payloads return `None`.
pub fn decode_anthropic_thinking_signature(
    prefix: &str,
    sig: &str,
) -> Option<Vec<AnthropicThinkingBlock>> {
    if prefix.is_empty() || sig.is_empty() {
        return None;
    }

    let envelope = decode_base64_tolerant(sig)?;
    let rest = envelope.strip_prefix(prefix.as_bytes())?;
    let parsed: Vec<AnthropicThinkingBlock> = serde_json::from_slice(rest).ok()?;
    if parsed.is_empty() || !parsed.iter().all(AnthropicThinkingBlock::is_valid) {
        return None;
    }
    Some(parsed)
}

/// Accumulator for Anthropic `thinking` and `redacted_thinking` blocks across a turn.
#[derive(Debug, Default)]
pub struct AnthropicThinkingAccumulator {
    blocks: Vec<AnthropicThinkingBlock>,
}

impl AnthropicThinkingAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Appends a finalized thinking block unless empty/invalid.
    pub fn push_block(&mut self, block: AnthropicThinkingBlock) {
        if block.is_valid() {
            self.blocks.push(block);
        }
    }

    /// Encodes and drains currently buffered thinking blocks for interleaved emission.
    pub fn drain_signature(&mut self, prefix: &str) -> Option<String> {
        let blocks = std::mem::take(&mut self.blocks);
        if blocks.is_empty() {
            return None;
        }
        encode_anthropic_thinking_signature(prefix, &blocks)
    }
}
