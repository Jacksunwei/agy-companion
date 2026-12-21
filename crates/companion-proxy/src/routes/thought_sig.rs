use bytes::Bytes;
use serde_json::{Map, Value};

const SKIP_THOUGHT_SIGNATURE_VALIDATOR: &str = "skip_thought_signature_validator";
const AGYC_SIG_PREFIX: &str = "agyc:";

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub(super) fn body_contains_thought_signature(body: &[u8]) -> bool {
    const CAMEL: &[u8] = b"thoughtSignature";
    const SNAKE: &[u8] = b"thought_signature";
    contains_bytes(body, CAMEL) || contains_bytes(body, SNAKE)
}

fn b64_val(b: u8, url_safe: bool) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' if !url_safe => Some(62),
        b'/' if !url_safe => Some(63),
        b'-' if url_safe => Some(62),
        b'_' if url_safe => Some(63),
        _ => None,
    }
}

fn base64_starts_with_agyc_with_alphabet(bytes: &[u8], url_safe: bool) -> bool {
    if bytes.len() < 7 {
        return false;
    }
    let pad = if bytes.ends_with(b"==") {
        2
    } else if bytes.ends_with(b"=") {
        1
    } else {
        0
    };
    if pad > 0 && !bytes.len().is_multiple_of(4) {
        return false;
    }
    let data = &bytes[..bytes.len() - pad];
    let rem = data.len() % 4;
    if rem == 1 || (pad == 1 && rem != 3) || (pad == 2 && rem != 2) {
        return false;
    }

    let mut first7 = [0u8; 7];
    for (idx, &b) in data.iter().enumerate() {
        let Some(val) = b64_val(b, url_safe) else {
            return false;
        };
        if idx < 7 {
            first7[idx] = val;
        }
    }

    if rem == 2 {
        let Some(last) = data.last().and_then(|&b| b64_val(b, url_safe)) else {
            return false;
        };
        if (last & 0x0f) != 0 {
            return false;
        }
    } else if rem == 3 {
        let Some(last) = data.last().and_then(|&b| b64_val(b, url_safe)) else {
            return false;
        };
        if (last & 0x03) != 0 {
            return false;
        }
    }

    let b0 = (first7[0] << 2) | (first7[1] >> 4);
    let b1 = (first7[1] << 4) | (first7[2] >> 2);
    let b2 = (first7[2] << 6) | first7[3];
    let b3 = (first7[4] << 2) | (first7[5] >> 4);
    let b4 = (first7[5] << 4) | (first7[6] >> 2);
    [b0, b1, b2, b3, b4] == *AGYC_SIG_PREFIX.as_bytes()
}

pub(super) fn is_companion_agyc_signature(sig: &str) -> bool {
    if sig.starts_with(AGYC_SIG_PREFIX) {
        return true;
    }
    let bytes = sig.as_bytes();
    base64_starts_with_agyc_with_alphabet(bytes, false)
        || base64_starts_with_agyc_with_alphabet(bytes, true)
}

fn has_any_agyc_signature(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let direct = ["thoughtSignature", "thought_signature"]
                .into_iter()
                .any(|k| {
                    map.get(k)
                        .and_then(Value::as_str)
                        .is_some_and(is_companion_agyc_signature)
                });
            direct || map.values().any(has_any_agyc_signature)
        }
        Value::Array(items) => items.iter().any(has_any_agyc_signature),
        _ => false,
    }
}

fn is_empty_or_thought_only_part(map: &Map<String, Value>) -> bool {
    map.iter()
        .all(|(k, v)| k == "thought" || (k == "text" && v.as_str().is_some_and(str::is_empty)))
}

fn is_function_call_part_map(map: &Map<String, Value>) -> bool {
    map.contains_key("functionCall") || map.contains_key("function_call")
}

fn is_function_call_part(value: &Value) -> bool {
    value.as_object().is_some_and(is_function_call_part_map)
}

fn part_has_surviving_signature(part: &Value) -> bool {
    let Some(map) = part.as_object() else {
        return false;
    };
    ["thoughtSignature", "thought_signature"]
        .into_iter()
        .any(|k| {
            map.get(k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
}

fn strip_agyc_signatures_from_map(map: &mut Map<String, Value>) -> bool {
    let mut removed = false;
    for key in ["thoughtSignature", "thought_signature"] {
        if map
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(is_companion_agyc_signature)
        {
            map.remove(key);
            removed = true;
        }
    }
    removed
}

fn strip_agyc_signatures_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            strip_agyc_signatures_from_map(map);
            for child in map.values_mut() {
                strip_agyc_signatures_value(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_agyc_signatures_value(item);
            }
        }
        _ => {}
    }
}

fn sanitize_contents_array(contents: &mut Vec<Value>) {
    let mut retained_turns = Vec::with_capacity(contents.len());

    for mut turn in std::mem::take(contents) {
        let mut drop_turn = false;

        if let Some(turn_map) = turn.as_object_mut() {
            let role_str = turn_map.get("role").and_then(Value::as_str);
            let explicit_model_role = role_str.is_some_and(|r| r.eq_ignore_ascii_case("model"));
            let has_fc_part = turn_map
                .get("parts")
                .and_then(Value::as_array)
                .is_some_and(|parts| parts.iter().any(is_function_call_part));
            let is_model_turn = explicit_model_role || (role_str.is_none() && has_fc_part);

            let mut dropped_any_part = false;
            if let Some(Value::Array(parts)) = turn_map.get_mut("parts") {
                let mut retained_parts = Vec::with_capacity(parts.len());

                for mut part in std::mem::take(parts) {
                    let part_had_agyc_sig = if let Some(part_map) = part.as_object_mut() {
                        let direct_removed = strip_agyc_signatures_from_map(part_map);
                        for val in part_map.values_mut() {
                            strip_agyc_signatures_value(val);
                        }
                        direct_removed
                    } else {
                        strip_agyc_signatures_value(&mut part);
                        false
                    };

                    let drop_part = part_had_agyc_sig
                        && !part_has_surviving_signature(&part)
                        && part.as_object().is_some_and(|m| {
                            m.get("thought").and_then(Value::as_bool) == Some(true)
                                || is_empty_or_thought_only_part(m)
                        });
                    if drop_part {
                        dropped_any_part = true;
                    } else {
                        retained_parts.push(part);
                    }
                }

                if dropped_any_part && retained_parts.is_empty() {
                    drop_turn = true;
                } else if is_model_turn
                    && !retained_parts.iter().any(part_has_surviving_signature)
                    && let Some(first_fc_idx) =
                        retained_parts.iter().position(is_function_call_part)
                    && let Some(fc_map) = retained_parts[first_fc_idx].as_object_mut()
                {
                    let sentinel_key = if fc_map.contains_key("function_call")
                        && !fc_map.contains_key("functionCall")
                    {
                        "thought_signature"
                    } else {
                        "thoughtSignature"
                    };
                    let alt_key = if sentinel_key == "thought_signature" {
                        "thoughtSignature"
                    } else {
                        "thought_signature"
                    };
                    fc_map.remove(alt_key);
                    fc_map.insert(
                        sentinel_key.to_string(),
                        Value::String(SKIP_THOUGHT_SIGNATURE_VALIDATOR.to_string()),
                    );
                }

                *parts = retained_parts;
            }

            for (k, v) in turn_map.iter_mut() {
                if k != "parts" {
                    strip_agyc_signatures_value(v);
                }
            }
        } else {
            strip_agyc_signatures_value(&mut turn);
        }

        if !drop_turn {
            retained_turns.push(turn);
        }
    }

    *contents = retained_turns;
}

/// Sanitizes companion-originated `agyc:*` `thoughtSignature`/`thought_signature` envelopes on
/// CloudCode Built-In generation requests so AI Studio/Codex/Anthropic/OpenRouter turns can switch
/// back to Antigravity Built-In models without corrupting native CloudCode signatures.
///
/// Returns `None` on both fast paths (no `thoughtSignature`/`thought_signature` substring, or no
/// `agyc:*` signature anywhere in the JSON payload), allowing callers to forward the original
/// `Bytes` untouched with zero re-serialization.
pub(super) fn sanitize_cloudcode_agyc_thought_signatures(body: &[u8]) -> Option<Bytes> {
    if !body_contains_thought_signature(body) {
        return None;
    }

    let mut parsed: Value = serde_json::from_slice(body).ok()?;
    if !parsed.is_object() || !has_any_agyc_signature(&parsed) {
        return None;
    }

    let root_obj = parsed.as_object_mut()?;
    if let Some(Value::Object(req_obj)) = root_obj.get_mut("request") {
        if let Some(Value::Array(contents)) = req_obj.get_mut("contents") {
            sanitize_contents_array(contents);
        }
        for (k, v) in req_obj.iter_mut() {
            if k != "contents" {
                strip_agyc_signatures_value(v);
            }
        }
    }

    if let Some(Value::Array(contents)) = root_obj.get_mut("contents") {
        sanitize_contents_array(contents);
    }

    for (k, v) in root_obj.iter_mut() {
        if k != "contents" && !(k == "request" && v.is_object()) {
            strip_agyc_signatures_value(v);
        }
    }

    serde_json::to_vec(&parsed).ok().map(Bytes::from)
}
