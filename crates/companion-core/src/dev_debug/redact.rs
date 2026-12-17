use std::collections::BTreeMap;

const SENSITIVE_HEADER_NAMES: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-goog-api-key",
    "x-api-key",
    "api-key",
    "x-sidecar-token",
    "x-codeium-csrf-token",
    "x-antigravity-csrf-token",
    "cookie",
    "set-cookie",
    "x-goog-authuser",
    "x-goog-user-project",
];

const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "key",
    "api_key",
    "apikey",
    "token",
    "access_token",
    "refresh_token",
    "auth",
    "secret",
    "code",
    "client_secret",
];

const MIN_GOOGLE_API_KEY_BODY_LEN: usize = 35;
const MIN_BEARER_TOKEN_LEN: usize = 16;

fn is_sensitive_header(lowercased_name: &str) -> bool {
    SENSITIVE_HEADER_NAMES.contains(&lowercased_name)
}

fn is_sensitive_query_key(lowercased_key: &str) -> bool {
    SENSITIVE_QUERY_KEYS.contains(&lowercased_key)
}

fn is_google_api_key_body_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_bearer_token_delim(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | ']' | '}' | '>' | ',' | ';' | '\\')
}

fn redact_sensitive_header_value(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() > 6
        && trimmed.is_char_boundary(6)
        && trimmed[..6].eq_ignore_ascii_case("bearer")
        && trimmed
            .as_bytes()
            .get(6)
            .is_some_and(|&b| b == b' ' || b == b'\t')
    {
        "Bearer <redacted>".to_string()
    } else {
        "<redacted>".to_string()
    }
}

/// Lowercases header names and masks sensitive auth/cookie/CSRF headers while preserving
/// the `"Bearer <redacted>"` prefix when the original value is Bearer-prefixed.
pub fn redact_headers<I, K, V>(headers: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut out = BTreeMap::new();
    for (name, value) in headers {
        let key = name.as_ref().trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let val = value.as_ref();
        if is_sensitive_header(&key) {
            let masked = redact_sensitive_header_value(val);
            out.entry(key)
                .and_modify(|existing: &mut String| {
                    if existing != "Bearer <redacted>" && masked == "Bearer <redacted>" {
                        *existing = masked.clone();
                    }
                })
                .or_insert(masked);
        } else {
            let scrubbed = redact_secret_patterns(val);
            out.entry(key)
                .and_modify(|existing: &mut String| {
                    if !existing.is_empty() && !scrubbed.is_empty() {
                        existing.push_str(", ");
                    }
                    existing.push_str(&scrubbed);
                })
                .or_insert(scrubbed);
        }
    }
    out
}

fn redact_url_userinfo(authority_and_rest: &str) -> String {
    let authority_end = authority_and_rest
        .find(['/', '?', '#'])
        .unwrap_or(authority_and_rest.len());
    let authority = &authority_and_rest[..authority_end];
    let rest = &authority_and_rest[authority_end..];
    if let Some(at_idx) = authority.rfind('@') {
        let userinfo = &authority[..at_idx];
        let host = &authority[at_idx + 1..];
        let masked_userinfo = if userinfo.contains(':') {
            "<redacted>:<redacted>"
        } else {
            "<redacted>"
        };
        format!("{masked_userinfo}@{host}{rest}")
    } else {
        authority_and_rest.to_string()
    }
}

fn decode_query_key(raw_key: &str) -> String {
    url::form_urlencoded::parse(raw_key.as_bytes())
        .next()
        .map(|(k, _)| k.into_owned())
        .unwrap_or_else(|| raw_key.to_string())
}

/// Masks sensitive query parameters (`key`, `api_key`, `apikey`, `token`, `access_token`,
/// `refresh_token`, `auth`, `secret`, `code`, `client_secret`) and URL userinfo while preserving
/// non-secret params such as `alt=sse`.
pub fn redact_url_or_path(raw: &str) -> String {
    let scrubbed_userinfo = if let Some(scheme_sep) = raw.find("://") {
        let prefix = &raw[..scheme_sep + 3];
        let after_scheme = &raw[scheme_sep + 3..];
        format!("{prefix}{}", redact_url_userinfo(after_scheme))
    } else {
        raw.to_string()
    };

    let (before_frag, opt_frag) = match scrubbed_userinfo.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (scrubbed_userinfo.as_str(), None),
    };

    let (base, opt_query) = match before_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (before_frag, None),
    };

    let mut out = redact_secret_patterns(base);

    if let Some(query) = opt_query {
        out.push('?');
        let mut first = true;
        for part in query.split('&') {
            if !first {
                out.push('&');
            }
            first = false;
            if part.is_empty() {
                continue;
            }
            if let Some((raw_k, _raw_v)) = part.split_once('=') {
                let decoded_k = decode_query_key(raw_k).trim().to_ascii_lowercase();
                if is_sensitive_query_key(&decoded_k) {
                    out.push_str(&redact_secret_patterns(raw_k));
                    out.push_str("=<redacted>");
                } else {
                    out.push_str(&redact_secret_patterns(part));
                }
            } else {
                out.push_str(&redact_secret_patterns(part));
            }
        }
    }

    if let Some(frag) = opt_frag {
        out.push('#');
        out.push_str(&redact_secret_patterns(frag));
    }

    out
}

/// Scrubs Google API key literals (`AIza[0-9A-Za-z_-]{35,}` -> `AIza<redacted>`) and Bearer
/// tokens (`Bearer <16+ non-whitespace>` -> `Bearer <redacted>`).
pub fn redact_secret_patterns(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;

    while i < text.len() {
        let prev_is_alnum = i > 0 && bytes[i - 1].is_ascii_alphanumeric();

        if text[i..].starts_with("AIza") {
            let body_len = bytes[i + 4..]
                .iter()
                .take_while(|&&b| is_google_api_key_body_byte(b))
                .count();
            if body_len >= MIN_GOOGLE_API_KEY_BODY_LEN {
                out.push_str("AIza<redacted>");
                i += 4 + body_len;
                continue;
            }
        }

        if !prev_is_alnum
            && text.len() - i > 6
            && text.is_char_boundary(i + 6)
            && text[i..i + 6].eq_ignore_ascii_case("bearer")
        {
            let ws_len = bytes[i + 6..]
                .iter()
                .take_while(|&&b| b == b' ' || b == b'\t')
                .count();
            if ws_len > 0 {
                let after_ws = &text[i + 6 + ws_len..];
                let token_byte_len = after_ws
                    .char_indices()
                    .find(|&(_, ch)| is_bearer_token_delim(ch))
                    .map_or(after_ws.len(), |(idx, _)| idx);
                let token = &after_ws[..token_byte_len];
                if token.chars().count() >= MIN_BEARER_TOKEN_LEN {
                    out.push_str("Bearer <redacted>");
                    i += 6 + ws_len + token_byte_len;
                    continue;
                }
            }
        }

        let ch = text[i..].chars().next().expect("valid UTF-8 char");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Recursively applies [`redact_secret_patterns`] to all string leaves in a JSON value.
pub fn redact_json_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(s) => {
            let scrubbed = redact_secret_patterns(s);
            if scrubbed != *s {
                *s = scrubbed;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_json_value(item);
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values_mut() {
                redact_json_value(val);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}
