//! Shared reasoning-effort extraction and error-mapping helpers for OpenCode Go dialects.

use serde_json::{Map, Value, json};

use companion_core::OpenCodeGoEffort;

use crate::translate_common::sanitize_upstream_error_slug;

/// Reads the reasoning effort Antigravity selected from Gemini `generationConfig.thinkingConfig`
/// (`thinkingLevel` as a name or Antigravity's numeric level, else `thinkingBudget`).
pub fn requested_effort_from_gemini(gemini_body: &[u8]) -> Option<OpenCodeGoEffort> {
    let root: Value = serde_json::from_slice(gemini_body).ok()?;
    requested_effort_from_gemini_root(root.as_object()?)
}

/// [`requested_effort_from_gemini`] over an already-parsed request object.
pub fn requested_effort_from_gemini_root(root: &Map<String, Value>) -> Option<OpenCodeGoEffort> {
    let gen_cfg = root
        .get("generationConfig")
        .or_else(|| root.get("generation_config"))?;
    let thinking = gen_cfg
        .get("thinkingConfig")
        .or_else(|| gen_cfg.get("thinking_config"))?;
    let level = thinking
        .get("thinkingLevel")
        .or_else(|| thinking.get("thinking_level"));
    let from_level = match level {
        Some(Value::String(s)) => {
            let upper = s.trim().to_ascii_uppercase();
            match upper.strip_prefix("THINKING_LEVEL_").unwrap_or(&upper) {
                "NONE" | "OFF" => Some(OpenCodeGoEffort::Off),
                "MINIMAL" => Some(OpenCodeGoEffort::Minimal),
                "LOW" => Some(OpenCodeGoEffort::Low),
                "MEDIUM" => Some(OpenCodeGoEffort::Medium),
                "HIGH" => Some(OpenCodeGoEffort::High),
                "XHIGH" | "EXTRA_HIGH" | "VERY_HIGH" | "EXTRA" => Some(OpenCodeGoEffort::XHigh),
                "MAX" => Some(OpenCodeGoEffort::Max),
                _ => None,
            }
        }
        // Antigravity's numeric levels: Low 1, Medium 2, High 3, Max 6, XHigh 7.
        Some(Value::Number(n)) => match n.as_i64() {
            Some(1 | 4) => Some(OpenCodeGoEffort::Low),
            Some(2) => Some(OpenCodeGoEffort::Medium),
            Some(3) => Some(OpenCodeGoEffort::High),
            Some(5 | 7 | 100) => Some(OpenCodeGoEffort::XHigh),
            Some(6 | 200) => Some(OpenCodeGoEffort::Max),
            _ => None,
        },
        _ => None,
    };
    from_level.or_else(|| {
        let budget = thinking
            .get("thinkingBudget")
            .or_else(|| thinking.get("thinking_budget"))
            .and_then(Value::as_i64)?;
        let include_thoughts = thinking
            .get("includeThoughts")
            .or_else(|| thinking.get("include_thoughts"))
            .and_then(Value::as_bool);
        Some(match budget {
            // `-1` is Gemini's dynamic budget; `0` alongside `includeThoughts` is a no-op.
            ..0 => return None,
            0 if include_thoughts == Some(true) => return None,
            0 => OpenCodeGoEffort::Off,
            1..=2048 => OpenCodeGoEffort::Low,
            2049..=8192 => OpenCodeGoEffort::Medium,
            _ => OpenCodeGoEffort::High,
        })
    })
}

/// Maps an upstream non-2xx response into a sanitized Gemini-style error JSON.
/// Matches strictly on safe `error.code` / `error.type` slugs with zero reflection of
/// free-form `error.message` (S2 / Charter C1).
pub fn sanitize_opencode_go_error_json(status: u16, body: &[u8]) -> (u16, Value) {
    let parsed = serde_json::from_slice::<Value>(body).ok();
    let code_slug = parsed
        .as_ref()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("response").and_then(|r| r.get("error")))
                .and_then(|e| {
                    e.get("code")
                        .and_then(Value::as_str)
                        .or_else(|| e.get("type").and_then(Value::as_str))
                })
        })
        .and_then(|raw| sanitize_upstream_error_slug(Some(raw)));
    let code_str = code_slug.as_deref().unwrap_or("");

    let (mapped, grpc, message) = match (status, code_str) {
        (401, _)
        | (_, "authentication_error" | "invalid_api_key" | "token_expired" | "unauthorized") => (
            401,
            "UNAUTHENTICATED",
            "OpenCode Go API key was rejected — check your key in Antigravity Companion settings",
        ),
        (403, _)
        | (
            _,
            "EntitlementError" | "entitlement_error" | "permission_denied" | "permission_error",
        ) => (
            403,
            "PERMISSION_DENIED",
            "OpenCode Go access denied — an active OpenCode Go subscription is required",
        ),
        (429, _)
        | (
            _,
            "rate_limit_error"
            | "rate_limit_exceeded"
            | "insufficient_quota"
            | "usage_limit_reached"
            | "quota_exceeded",
        ) => (
            429,
            "RESOURCE_EXHAUSTED",
            "OpenCode Go usage limit or rate limit reached",
        ),
        (529, _) | (_, "overloaded_error" | "api_error") => {
            (503, "UNAVAILABLE", "OpenCode Go upstream service error")
        }
        (_, "context_length_exceeded") => (
            400,
            "INVALID_ARGUMENT",
            "Request exceeds OpenCode Go model context limit",
        ),
        (404, _) | (_, "model_not_found" | "not_found_error") => {
            (404, "NOT_FOUND", "OpenCode Go model or endpoint not found")
        }
        (413, _) | (_, "request_too_large") => (
            413,
            "INVALID_ARGUMENT",
            "Request payload exceeds OpenCode Go size limit",
        ),
        (408 | 504, _) => (
            504,
            "DEADLINE_EXCEEDED",
            "OpenCode Go upstream request timed out",
        ),
        (400, _) | (_, "invalid_request_error") => {
            (400, "INVALID_ARGUMENT", "OpenCode Go rejected the request")
        }
        (code, _) if (400..500).contains(&code) => {
            (code, "INVALID_ARGUMENT", "OpenCode Go rejected the request")
        }
        _ => (503, "UNAVAILABLE", "OpenCode Go upstream service error"),
    };
    (
        mapped,
        json!({ "error": { "code": mapped, "message": message, "status": grpc } }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requested_effort_reads_gemini_thinking_config() {
        let effort = |cfg: Value| {
            requested_effort_from_gemini(
                &serde_json::to_vec(&json!({ "generationConfig": { "thinkingConfig": cfg } }))
                    .unwrap(),
            )
        };
        assert_eq!(
            effort(json!({ "thinkingLevel": "MAX" })),
            Some(OpenCodeGoEffort::Max)
        );
        assert_eq!(
            effort(json!({ "thinkingLevel": "THINKING_LEVEL_HIGH" })),
            Some(OpenCodeGoEffort::High)
        );
        assert_eq!(
            effort(json!({ "thinkingLevel": "minimal" })),
            Some(OpenCodeGoEffort::Minimal)
        );
        assert_eq!(
            effort(json!({ "thinkingLevel": 6 })),
            Some(OpenCodeGoEffort::Max)
        );
        assert_eq!(
            effort(json!({ "thinkingLevel": 7 })),
            Some(OpenCodeGoEffort::XHigh)
        );
        assert_eq!(
            effort(json!({ "thinkingLevel": 1 })),
            Some(OpenCodeGoEffort::Low)
        );
        assert_eq!(
            effort(json!({ "thinkingLevel": "NONE" })),
            Some(OpenCodeGoEffort::Off)
        );
        assert_eq!(
            effort(json!({ "thinkingBudget": 1024 })),
            Some(OpenCodeGoEffort::Low)
        );
        assert_eq!(
            effort(json!({ "thinkingBudget": 50000 })),
            Some(OpenCodeGoEffort::High)
        );
        assert_eq!(
            effort(json!({ "thinkingBudget": 0 })),
            Some(OpenCodeGoEffort::Off)
        );
        assert_eq!(
            effort(json!({ "thinkingBudget": -1 })),
            None,
            "dynamic budget"
        );
        assert_eq!(
            effort(json!({ "thinkingBudget": 0, "includeThoughts": true })),
            None
        );
        assert_eq!(effort(json!({ "includeThoughts": true })), None);
        assert_eq!(requested_effort_from_gemini(b"{}"), None);
        assert_eq!(requested_effort_from_gemini(b"not json"), None);
    }

    #[test]
    fn upstream_errors_are_mapped_without_reflecting_raw_message() {
        let body = br#"{"type":"error","error":{"type":"EntitlementError","message":"secret-prompt-snippet"}}"#;
        let (status, json) = sanitize_opencode_go_error_json(403, body);
        assert_eq!(status, 403);
        assert_eq!(json["error"]["status"], "PERMISSION_DENIED");
        let msg = json["error"]["message"].as_str().unwrap();
        assert!(msg.contains("subscription is required"), "{msg}");
        assert!(!msg.contains("secret-prompt-snippet"), "{msg}");

        // Auth error slug even on HTTP 400 maps to 401 and never reflects tokens.
        let (status, json) = sanitize_opencode_go_error_json(
            400,
            br#"{"error":{"code":"invalid_api_key","message":"bad key sk-123"}}"#,
        );
        assert_eq!(status, 401);
        assert_eq!(json["error"]["status"], "UNAUTHENTICATED");
        assert!(
            !json["error"]["message"]
                .as_str()
                .unwrap()
                .contains("sk-123")
        );

        let (status, json) = sanitize_opencode_go_error_json(
            400,
            br#"{"error":{"message":"echoed user prompt text"}}"#,
        );
        assert_eq!(status, 400);
        assert!(
            !json["error"]["message"]
                .as_str()
                .unwrap()
                .contains("echoed user prompt")
        );
        assert_eq!(sanitize_opencode_go_error_json(502, b"").0, 503);
    }
}
