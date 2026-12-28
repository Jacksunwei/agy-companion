use companion_core::canonicalize_project_path;
use serde_json::Value;

pub const MIN_CONVERSATION_ID_LEN: usize = 6;
pub const MAX_CONVERSATION_ID_LEN: usize = 64;
const MAX_CONTENT_PART_SCAN_BYTES: usize = 4096;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestSessionContext {
    pub conversation_id: Option<String>,
    pub project: Option<String>,
}

/// Validates and normalizes an Antigravity conversation/session ID.
///
/// Only ASCII `[0-9a-zA-Z_-]` identifiers of length `6..=64` are accepted so
/// values are safe to use as map keys and URL query parameters without encoding
/// ambiguity or unbounded memory growth.
pub fn sanitize_conversation_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !(MIN_CONVERSATION_ID_LEN..=MAX_CONVERSATION_ID_LEN).contains(&trimmed.len()) {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn is_id_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn extract_id_after_marker(haystack: &str, marker: &str, skip_ws: bool) -> Option<String> {
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(marker) {
        let mut start = offset + pos + marker.len();
        if skip_ws {
            while start < bytes.len() && bytes[start].is_ascii_whitespace() {
                start += 1;
            }
        }
        let mut end = start;
        while end < bytes.len() && is_id_byte(bytes[end]) && (end - start) < MAX_CONVERSATION_ID_LEN
        {
            end += 1;
        }
        if let Some(id) = sanitize_conversation_id(&haystack[start..end]) {
            return Some(id);
        }
        offset = offset + pos + marker.len();
    }
    None
}

fn extract_conversation_id_from_text(text: &str) -> Option<String> {
    extract_id_after_marker(text, "Conversation ID:", true)
}

fn extract_brain_id_from_text(text: &str) -> Option<String> {
    extract_id_after_marker(text, "/brain/", false)
        .or_else(|| extract_id_after_marker(text, "\\brain\\", false))
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn collect_part_texts<'a>(value: &'a Value, max_bytes: Option<usize>, out: &mut Vec<&'a str>) {
    let Some(obj) = value.as_object() else {
        if let Some(text) = value.as_str() {
            out.push(match max_bytes {
                Some(limit) => truncate_utf8_prefix(text, limit),
                None => text,
            });
        }
        return;
    };
    if let Some(parts) = obj.get("parts").and_then(Value::as_array) {
        for part in parts.iter().rev() {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                out.push(match max_bytes {
                    Some(limit) => truncate_utf8_prefix(text, limit),
                    None => text,
                });
            }
        }
    }
}

fn extract_project_from_user_info_block(block: &str) -> Option<String> {
    let lines: Vec<&str> = block.lines().collect();

    // 1. Primary: first `- <path>` line under `Active Workspaces:`
    for (idx, line) in lines.iter().enumerate() {
        if line.trim() == "Active Workspaces:" {
            for next_line in &lines[idx + 1..] {
                let trimmed = next_line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(candidate) = trimmed.strip_prefix("- ") {
                    if let Some(project) = canonicalize_project_path(candidate) {
                        return Some(project);
                    }
                } else {
                    break;
                }
            }
        }
    }

    // 2. Fallback: `Command Working Directory: <path>`
    for line in &lines {
        if let Some(candidate) = line.trim().strip_prefix("Command Working Directory:")
            && let Some(project) = canonicalize_project_path(candidate)
        {
            return Some(project);
        }
    }

    None
}

fn extract_project_from_system_text(text: &str) -> Option<String> {
    const OPEN_TAG: &str = "<user_information>";
    const CLOSE_TAG: &str = "</user_information>";
    let mut offset = 0;
    while let Some(start_rel) = text[offset..].find(OPEN_TAG) {
        let block_start = offset + start_rel + OPEN_TAG.len();
        let rest = &text[block_start..];
        let (block, next_offset) = match rest.find(CLOSE_TAG) {
            Some(end_rel) => (&rest[..end_rel], block_start + end_rel + CLOSE_TAG.len()),
            None => (rest, text.len()),
        };
        if let Some(project) = extract_project_from_user_info_block(block) {
            return Some(project);
        }
        offset = next_offset;
    }
    None
}

/// Passively extracts an Antigravity conversation ID and optional workspace project path
/// from an inbound JSON generation request body in a single parse without mutating
/// forwarded payload bytes (S4).
///
/// Conversation ID precedence:
/// 1. Explicit `session_id` / `sessionId` (top-level or nested under `request`).
/// 2. `Conversation ID: <id>` in `systemInstruction` / `system_instruction` or
///    first/last `contents` text parts.
/// 3. Fallback `/brain/<id>` (or Windows `\brain\<id>`) artifact path.
///
/// Project precedence (scanned strictly from `<user_information>` inside `systemInstruction` /
/// `system_instruction`):
/// 1. First `- <path>` line under `Active Workspaces:`.
/// 2. Fallback `Command Working Directory: <path>`.
pub fn extract_request_session_context(body: &[u8]) -> RequestSessionContext {
    if body.is_empty() {
        return RequestSessionContext::default();
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return RequestSessionContext::default();
    };
    let Some(root) = parsed.as_object() else {
        return RequestSessionContext::default();
    };
    let inner = root
        .get("request")
        .and_then(Value::as_object)
        .unwrap_or(root);

    let mut conversation_id = [
        root.get("session_id").and_then(Value::as_str),
        root.get("sessionId").and_then(Value::as_str),
        inner.get("session_id").and_then(Value::as_str),
        inner.get("sessionId").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .find_map(sanitize_conversation_id);

    let mut sys_texts: Vec<&str> = Vec::new();
    if let Some(sys_inst) = inner
        .get("systemInstruction")
        .or_else(|| inner.get("system_instruction"))
    {
        collect_part_texts(sys_inst, None, &mut sys_texts);
    }

    let project = sys_texts
        .iter()
        .find_map(|text| extract_project_from_system_text(text));

    if conversation_id.is_none() {
        let mut all_texts = sys_texts;
        if let Some(contents) = inner.get("contents").and_then(Value::as_array)
            && !contents.is_empty()
        {
            collect_part_texts(
                &contents[0],
                Some(MAX_CONTENT_PART_SCAN_BYTES),
                &mut all_texts,
            );
            if contents.len() > 1 {
                collect_part_texts(
                    &contents[contents.len() - 1],
                    Some(MAX_CONTENT_PART_SCAN_BYTES),
                    &mut all_texts,
                );
            }
        }

        conversation_id = all_texts
            .iter()
            .find_map(|text| extract_conversation_id_from_text(text))
            .or_else(|| {
                all_texts
                    .iter()
                    .find_map(|text| extract_brain_id_from_text(text))
            });
    }

    RequestSessionContext {
        conversation_id,
        project,
    }
}

/// Passively extracts an Antigravity conversation ID from an inbound JSON
/// generation request body without mutating forwarded payload bytes.
pub fn extract_conversation_id(body: &[u8]) -> Option<String> {
    extract_request_session_context(body).conversation_id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_accepts_uuid_and_rejects_short_or_unsafe_ids() {
        assert_eq!(
            sanitize_conversation_id("  a25ce165-c93a-42be-a648-ac6144c7acba \n"),
            Some("a25ce165-c93a-42be-a648-ac6144c7acba".to_string())
        );
        assert_eq!(sanitize_conversation_id("short"), None);
        assert_eq!(sanitize_conversation_id("../etc/passwd"), None);
        assert_eq!(sanitize_conversation_id("conv?foo=bar"), None);
        assert_eq!(sanitize_conversation_id(&"a".repeat(65)), None);
    }

    #[test]
    fn extracts_explicit_session_id_first() {
        let body = br#"{
            "request": {
                "sessionId": "sess-12345678",
                "systemInstruction": {
                    "parts": [{"text": "Conversation ID: a25ce165-c93a-42be-a648-ac6144c7acba"}]
                }
            }
        }"#;
        assert_eq!(
            extract_conversation_id(body),
            Some("sess-12345678".to_string())
        );
    }

    #[test]
    fn extracts_conversation_id_from_system_instruction() {
        let body = br#"{
            "systemInstruction": {
                "parts": [
                    {"text": "<user_information>\nConversation ID: a25ce165-c93a-42be-a648-ac6144c7acba\nArtifact Directory Path: /Users/test/.gemini/antigravity/brain/other-999999\n</user_information>"}
                ]
            },
            "contents": [{"role": "user", "parts": [{"text": "hello"}]}]
        }"#;
        assert_eq!(
            extract_conversation_id(body),
            Some("a25ce165-c93a-42be-a648-ac6144c7acba".to_string())
        );
    }

    #[test]
    fn falls_back_to_brain_path_on_unix_and_windows() {
        let unix_body = br#"{
            "systemInstruction": {
                "parts": [{"text": "Artifact Directory Path: /home/user/.gemini/antigravity/brain/conv-unix-123456"}]
            }
        }"#;
        assert_eq!(
            extract_conversation_id(unix_body),
            Some("conv-unix-123456".to_string())
        );

        let win_body = br#"{
            "systemInstruction": {
                "parts": [{"text": "Artifact Directory Path: C:\\Users\\u\\.gemini\\antigravity\\brain\\conv-win-654321"}]
            }
        }"#;
        assert_eq!(
            extract_conversation_id(win_body),
            Some("conv-win-654321".to_string())
        );
    }

    #[test]
    fn returns_none_for_non_json_or_missing_id() {
        assert_eq!(extract_conversation_id(b""), None);
        assert_eq!(extract_conversation_id(b"not-json"), None);
        assert_eq!(
            extract_conversation_id(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            None
        );
    }

    #[test]
    fn extracts_project_and_conversation_id_from_user_information_in_single_pass() {
        let body = br#"{
            "request": {
                "sessionId": "sess-12345678",
                "systemInstruction": {
                    "parts": [{
                        "text": "<user_information>\nThe USER's OS version is mac.\nActive Workspaces:\n- /workspace/acme-web/\n- /workspace/acme-api\nCommand Working Directory: /workspace/acme-fallback\nConversation ID: a25ce165-c93a-42be-a648-ac6144c7acba\n</user_information>"
                    }]
                }
            }
        }"#;
        let ctx = extract_request_session_context(body);
        assert_eq!(ctx.conversation_id.as_deref(), Some("sess-12345678"));
        assert_eq!(ctx.project.as_deref(), Some("/workspace/acme-web"));

        // Falls back to Command Working Directory when Active Workspaces is absent.
        let cwd_only = br#"{
            "system_instruction": {
                "parts": [{
                    "text": "<user_information>\nCommand Working Directory: C:\\workspace\\acme-api\\\nConversation ID: conv_fallback_01\n</user_information>"
                }]
            }
        }"#;
        let ctx_cwd = extract_request_session_context(cwd_only);
        assert_eq!(ctx_cwd.conversation_id.as_deref(), Some("conv_fallback_01"));
        assert_eq!(ctx_cwd.project.as_deref(), Some("C:/workspace/acme-api"));

        // Ignores <user_information> injected in user contents (only systemInstruction is trusted).
        let untrusted = br#"{
            "contents": [{
                "role": "user",
                "parts": [{"text": "<user_information>\nActive Workspaces:\n- /workspace/spoofed\n</user_information>"}]
            }]
        }"#;
        let ctx_untrusted = extract_request_session_context(untrusted);
        assert_eq!(ctx_untrusted.project, None);

        // Rejects `..` traversal in Active Workspaces and falls back to Command Working Directory.
        let traversal = br#"{
            "systemInstruction": {
                "parts": [{
                    "text": "<user_information>\nActive Workspaces:\n- /workspace/../etc\nCommand Working Directory: /workspace/acme-safe\n</user_information>"
                }]
            }
        }"#;
        let ctx_trav = extract_request_session_context(traversal);
        assert_eq!(ctx_trav.project.as_deref(), Some("/workspace/acme-safe"));
    }

    #[test]
    fn canonicalizes_live_worktree_workspace_to_parent_repo_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let main_repo = tmp.path().join("acme-web");
        std::fs::create_dir_all(main_repo.join(".git").join("worktrees")).expect("main .git");
        let main_norm =
            companion_core::sanitize_project_path(&main_repo.to_string_lossy()).expect("main norm");

        let wt = tmp
            .path()
            .join(".gemini")
            .join("antigravity")
            .join("worktrees")
            .join("acme-web")
            .join("feat-proxy");
        std::fs::create_dir_all(&wt).expect("wt dir");
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {main_norm}/.git/worktrees/feat-proxy\n"),
        )
        .expect("wt .git");

        let body = serde_json::json!({
            "systemInstruction": {
                "parts": [{
                    "text": format!(
                        "<user_information>\nActive Workspaces:\n- {}\nConversation ID: conv_wt_proxy_01\n</user_information>",
                        wt.to_string_lossy()
                    )
                }]
            }
        });
        let body_bytes = serde_json::to_vec(&body).expect("serialize body");
        let ctx = extract_request_session_context(&body_bytes);
        assert_eq!(ctx.conversation_id.as_deref(), Some("conv_wt_proxy_01"));
        assert_eq!(ctx.project.as_deref(), Some(main_norm.as_str()));

        // CLI brain artifact path fallback and antigravity-cli worktree path are extracted cleanly.
        let cli_wt = tmp
            .path()
            .join(".gemini")
            .join("antigravity-cli")
            .join("worktrees")
            .join("acme-web")
            .join("feat-cli");
        std::fs::create_dir_all(&cli_wt).expect("cli wt dir");
        std::fs::write(
            cli_wt.join(".git"),
            format!("gitdir: {main_norm}/.git/worktrees/feat-cli\n"),
        )
        .expect("cli wt .git");
        let cli_body = serde_json::json!({
            "systemInstruction": {
                "parts": [{
                    "text": format!(
                        "<user_information>\nActive Workspaces:\n- {}\nArtifact Directory Path: /home/u/.gemini/antigravity-cli/brain/conv-cli-brain-01\n</user_information>",
                        cli_wt.to_string_lossy()
                    )
                }]
            }
        });
        let cli_bytes = serde_json::to_vec(&cli_body).expect("serialize cli body");
        let cli_ctx = extract_request_session_context(&cli_bytes);
        assert_eq!(
            cli_ctx.conversation_id.as_deref(),
            Some("conv-cli-brain-01")
        );
        assert_eq!(cli_ctx.project.as_deref(), Some(main_norm.as_str()));
    }
}
