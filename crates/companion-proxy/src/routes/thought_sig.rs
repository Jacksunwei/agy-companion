use bytes::Bytes;
use companion_providers::{ByteStream, ProviderError};
use futures_util::StreamExt;

pub(super) const THOUGHT_SIG_ERROR_SNIFF_MAX_BYTES: usize = 64 * 1024;
const SKIP_THOUGHT_SIGNATURE_VALIDATOR: &str = "skip_thought_signature_validator";

pub(super) struct SniffedErrorPrefix {
    pub(super) sniffed: Vec<u8>,
    pub(super) leftover: Option<Bytes>,
    pub(super) stream_err: Option<ProviderError>,
    pub(super) remainder: ByteStream,
}

pub(super) async fn sniff_error_prefix(
    mut remainder: ByteStream,
    max_bytes: usize,
) -> SniffedErrorPrefix {
    let mut sniffed = Vec::new();
    let mut leftover: Option<Bytes> = None;
    let mut stream_err: Option<ProviderError> = None;

    while sniffed.len() < max_bytes {
        match remainder.next().await {
            Some(Ok(chunk)) => {
                if chunk.is_empty() {
                    continue;
                }
                let remaining = max_bytes - sniffed.len();
                if chunk.len() > remaining {
                    sniffed.extend_from_slice(&chunk[..remaining]);
                    leftover = Some(chunk.slice(remaining..));
                    break;
                }
                sniffed.extend_from_slice(&chunk);
            }
            Some(Err(err)) => {
                stream_err = Some(err);
                break;
            }
            None => break,
        }
    }

    SniffedErrorPrefix {
        sniffed,
        leftover,
        stream_err,
        remainder,
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

pub(super) fn body_contains_thought_signature(body: &[u8]) -> bool {
    const CAMEL: &[u8] = b"thoughtSignature";
    const SNAKE: &[u8] = b"thought_signature";
    contains_bytes(body, CAMEL) || contains_bytes(body, SNAKE)
}

pub(super) fn body_contains_function_call(body: &[u8]) -> bool {
    const CAMEL: &[u8] = b"functionCall";
    const SNAKE: &[u8] = b"function_call";
    contains_bytes(body, CAMEL) || contains_bytes(body, SNAKE)
}

pub(super) fn is_invalid_thought_signature_error(body: &[u8]) -> bool {
    const REASON: &[u8] = b"INVALID_THOUGHT_SIGNATURE";
    const MSG: &[u8] = b"Corrupted thought signature";
    const TYPE_BYTES: &[u8] = b"TYPE_BYTES";
    const BASE64_FAIL: &[u8] = b"Base64 decoding failed";
    if contains_bytes(body, REASON) || contains_bytes(body, MSG) {
        return true;
    }
    // Google's REST/proto3 JSON transcoder rejects non-base64 foreign thoughtSignature
    // values (such as Codex's `agyc:codex:v1:...` namespace) with 400 INVALID_ARGUMENT
    // mentioning `thought_signature`/`thoughtSignature` + `TYPE_BYTES` / `Base64 decoding failed`.
    body_contains_thought_signature(body)
        && (contains_bytes(body, TYPE_BYTES) || contains_bytes(body, BASE64_FAIL))
}

pub(super) fn is_missing_thought_signature_error(body: &[u8]) -> bool {
    body_contains_thought_signature(body) && contains_ascii_case_insensitive(body, b"missing")
}

fn is_empty_or_thought_only_part(map: &serde_json::Map<String, serde_json::Value>) -> bool {
    map.iter()
        .all(|(k, v)| k == "thought" || (k == "text" && v.as_str().is_some_and(str::is_empty)))
}

fn is_function_call_part_map(map: &serde_json::Map<String, serde_json::Value>) -> bool {
    map.contains_key("functionCall") || map.contains_key("function_call")
}

fn is_function_call_part(value: &serde_json::Value) -> bool {
    value.as_object().is_some_and(is_function_call_part_map)
}

fn has_sentinel_signature(map: &serde_json::Map<String, serde_json::Value>) -> bool {
    map.get("thoughtSignature")
        .and_then(serde_json::Value::as_str)
        == Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR)
        || map
            .get("thought_signature")
            .and_then(serde_json::Value::as_str)
            == Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR)
}

fn strip_non_sentinel_signatures_from_part_map(
    part_map: &mut serde_json::Map<String, serde_json::Value>,
) -> bool {
    let is_fc = is_function_call_part_map(part_map);
    let mut direct_removed = false;

    if is_fc {
        let camel_is_sentinel = part_map
            .get("thoughtSignature")
            .and_then(serde_json::Value::as_str)
            == Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR);
        let snake_is_sentinel = part_map
            .get("thought_signature")
            .and_then(serde_json::Value::as_str)
            == Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR);

        if camel_is_sentinel {
            if part_map.remove("thought_signature").is_some() {
                direct_removed = true;
            }
        } else if snake_is_sentinel {
            if part_map.remove("thoughtSignature").is_some() {
                direct_removed = true;
            }
        } else {
            if part_map.remove("thoughtSignature").is_some() {
                direct_removed = true;
            }
            if part_map.remove("thought_signature").is_some() {
                direct_removed = true;
            }
        }
    } else {
        if part_map.remove("thoughtSignature").is_some() {
            direct_removed = true;
        }
        if part_map.remove("thought_signature").is_some() {
            direct_removed = true;
        }
    }

    direct_removed
}

fn strip_non_sentinel_signatures_value(value: &mut serde_json::Value) -> bool {
    let mut removed = false;
    match value {
        serde_json::Value::Object(map) => {
            if strip_non_sentinel_signatures_from_part_map(map) {
                removed = true;
            }
            for (key, child) in map.iter_mut() {
                if key == "parts"
                    && let serde_json::Value::Array(parts) = child
                {
                    let mut retained = Vec::with_capacity(parts.len());
                    for mut part in std::mem::take(parts) {
                        let part_had_sig = if let serde_json::Value::Object(part_map) = &mut part {
                            let direct_removed =
                                strip_non_sentinel_signatures_from_part_map(part_map);
                            let nested_removed = part_map
                                .values_mut()
                                .fold(false, |acc, v| acc | strip_non_sentinel_signatures_value(v));
                            if direct_removed || nested_removed {
                                removed = true;
                            }
                            direct_removed
                        } else {
                            if strip_non_sentinel_signatures_value(&mut part) {
                                removed = true;
                            }
                            false
                        };

                        let drop_part = part_had_sig
                            && part.as_object().is_some_and(is_empty_or_thought_only_part);
                        if !drop_part {
                            retained.push(part);
                        }
                    }
                    *parts = retained;
                } else if strip_non_sentinel_signatures_value(child) {
                    removed = true;
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if strip_non_sentinel_signatures_value(item) {
                    removed = true;
                }
            }
        }
        _ => {}
    }
    removed
}

pub(super) fn heal_thought_signatures_for_retry(body: &[u8]) -> Option<Bytes> {
    let mut parsed: serde_json::Value = serde_json::from_slice(body).ok()?;
    let mut mutated = false;

    let root_obj = parsed.as_object_mut()?;

    if let Some(serde_json::Value::Array(contents)) = root_obj.get_mut("contents") {
        let mut retained_turns = Vec::with_capacity(contents.len());
        for mut turn in std::mem::take(contents) {
            let mut drop_turn = false;
            if let serde_json::Value::Object(turn_map) = &mut turn {
                let role_str = turn_map.get("role").and_then(serde_json::Value::as_str);
                let explicit_model_role = role_str.is_some_and(|r| r.eq_ignore_ascii_case("model"));
                let has_fc_part = turn_map
                    .get("parts")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|parts| parts.iter().any(is_function_call_part));
                let is_model_turn = explicit_model_role || (role_str.is_none() && has_fc_part);

                let turn_saw_snake_case = turn_map
                    .get("parts")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|parts| {
                        parts.iter().any(|p| {
                            p.as_object().is_some_and(|m| {
                                m.contains_key("function_call")
                                    || m.contains_key("thought_signature")
                            })
                        })
                    });

                let mut dropped_any_part = false;
                if let Some(serde_json::Value::Array(parts)) = turn_map.get_mut("parts") {
                    let mut retained_parts = Vec::with_capacity(parts.len());
                    for mut part in std::mem::take(parts) {
                        let part_had_sig = if let serde_json::Value::Object(part_map) = &mut part {
                            let direct_removed =
                                strip_non_sentinel_signatures_from_part_map(part_map);
                            let nested_removed = part_map
                                .values_mut()
                                .fold(false, |acc, v| acc | strip_non_sentinel_signatures_value(v));
                            if direct_removed || nested_removed {
                                mutated = true;
                            }
                            direct_removed
                        } else {
                            if strip_non_sentinel_signatures_value(&mut part) {
                                mutated = true;
                            }
                            false
                        };

                        let drop_part = part_had_sig
                            && part.as_object().is_some_and(is_empty_or_thought_only_part);
                        if drop_part {
                            dropped_any_part = true;
                            mutated = true;
                        } else {
                            retained_parts.push(part);
                        }
                    }

                    if dropped_any_part && retained_parts.is_empty() {
                        drop_turn = true;
                        mutated = true;
                    } else if is_model_turn
                        && let Some(first_fc_idx) =
                            retained_parts.iter().position(is_function_call_part)
                        && let Some(fc_map) = retained_parts[first_fc_idx].as_object_mut()
                        && !has_sentinel_signature(fc_map)
                    {
                        let sentinel_key =
                            if fc_map.contains_key("function_call") || turn_saw_snake_case {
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
                            serde_json::Value::String(SKIP_THOUGHT_SIGNATURE_VALIDATOR.to_string()),
                        );
                        mutated = true;
                    }

                    *parts = retained_parts;
                }

                for (k, v) in turn_map.iter_mut() {
                    if k != "parts" && strip_non_sentinel_signatures_value(v) {
                        mutated = true;
                    }
                }
            } else if strip_non_sentinel_signatures_value(&mut turn) {
                mutated = true;
            }

            if !drop_turn {
                retained_turns.push(turn);
            }
        }
        *contents = retained_turns;
    }

    for (key, val) in root_obj.iter_mut() {
        if key != "contents" && strip_non_sentinel_signatures_value(val) {
            mutated = true;
        }
    }

    if !mutated {
        return None;
    }
    serde_json::to_vec(&parsed).ok().map(Bytes::from)
}

pub(super) fn replay_buffered_stream(
    prefix: Bytes,
    leftover: Option<Bytes>,
    stream_err: Option<ProviderError>,
    remainder: ByteStream,
) -> ByteStream {
    let mut head: Vec<Result<Bytes, ProviderError>> = Vec::with_capacity(3);
    if !prefix.is_empty() {
        head.push(Ok(prefix));
    }
    if let Some(tail) = leftover
        && !tail.is_empty()
    {
        head.push(Ok(tail));
    }
    if let Some(err) = stream_err {
        head.push(Err(err));
        return Box::pin(futures_util::stream::iter(head));
    }
    Box::pin(futures_util::stream::iter(head).chain(remainder))
}
