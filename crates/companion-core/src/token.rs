use std::fmt;

use serde::{Deserialize, Serialize};

/// Generates a fresh 256-bit cryptographically random bearer token
/// encoded as 64 lowercase hexadecimal characters.
pub fn generate_bearer_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(encode_hex_lower(&bytes))
}

/// Compares two byte slices in constant time with respect to their contents
/// when they have equal length.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Redacted wrapper for the loopback proxy control token persisted in `0600` `proxy.pid`.
///
/// - `Debug` always emits `"[REDACTED]"` per `S2`.
/// - Intentionally omits `Display`, `Deref`, and `AsRef<str>` to prevent accidental leaks.
/// - Serializes and deserializes transparently as a JSON string.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RedactedControlToken(String);

impl RedactedControlToken {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for RedactedControlToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_bearer_token_returns_64_lowercase_hex_chars_and_is_unique() {
        let first = generate_bearer_token().expect("generate first bearer token");
        let second = generate_bearer_token().expect("generate second bearer token");

        assert_eq!(first.len(), 64);
        assert_eq!(second.len(), 64);
        assert!(
            first
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "first token must be lowercase hex: {first}"
        );
        assert!(
            second
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "second token must be lowercase hex: {second}"
        );
        assert_ne!(first, second);
    }

    #[test]
    fn constant_time_eq_handles_equal_unequal_and_mismatched_lengths() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"secret-token-123", b"secret-token-123"));
        assert!(!constant_time_eq(b"secret-token-123", b"secret-token-124"));
        assert!(!constant_time_eq(b"secret-token-123", b"secret-token-12"));
        assert!(!constant_time_eq(b"", b"a"));
        assert!(!constant_time_eq(b"\x00\xff", b"\x00\xfe"));
    }

    #[test]
    fn redacted_control_token_redacts_debug_and_roundtrips_json_as_string() {
        let raw = "0123456789abcdef0123456789abcdef";
        let token = RedactedControlToken::new(raw);
        assert_eq!(token.expose(), raw);
        assert!(!token.is_empty());
        assert_eq!(format!("{token:?}"), "[REDACTED]");
        assert!(!format!("{token:?}").contains(raw));

        let json = serde_json::to_string(&token).expect("serialize token");
        assert_eq!(json, format!("\"{raw}\""));
        let decoded: RedactedControlToken = serde_json::from_str(&json).expect("deserialize token");
        assert_eq!(decoded, token);
    }
}
