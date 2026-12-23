/// Generates a fresh 256-bit cryptographically random bearer token
/// encoded as 64 lowercase hexadecimal characters.
pub fn generate_bearer_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(encode_hex_lower(&bytes))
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
}
