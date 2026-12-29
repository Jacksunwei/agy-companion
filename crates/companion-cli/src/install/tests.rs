use std::collections::BTreeMap;
use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};

use companion_core::fs_safe::TempPathGuard;
use companion_providers::LoopbackProxyClient;
use tempfile::TempDir;

use super::bundle::{
    EMBEDDED_PLUGIN_FILES, PLUGIN_DIR_NAME, STABLE_BIN_NAME, files_have_identical_bytes,
    is_companion_plugin_dir, select_fresh_install_port, swap_plugin_dir_two_step,
    write_staged_plugin_dir,
};
#[cfg(unix)]
use super::proxy::verify_same_version_replacement_owner;
use super::proxy::{
    InstallProxyContext, ProxyReplaceReason, classify_proxy_replacement,
    ensure_installed_proxy_running,
};
use super::safety::{
    ExistingDirSafety, inspect_existing_dir, inspect_gemini_subpath_chain, usage_dir_under_dir,
};
#[cfg(unix)]
use super::safety::{ensure_non_symlink_dir, inspect_non_symlink_rel_chain};
use super::windows::{
    WINDOWS_SHORTCUT_NAME, patch_windows_mcp_config_from_str,
    patch_windows_sidecar_config_from_str, ps_single_quote, reject_ps_path_newlines,
    render_windows_mcp_config, render_windows_shortcut_ps_script, render_windows_sidecar_config,
    resolve_windows_shortcut_path,
};
use super::{is_versioned_bin_subdir_name, prune_old_versioned_bin_dirs};
use crate::CliError;
use crate::daemon::{PROXY_PID_FILENAME, ProxyPidInfo, read_proxy_pid};
use crate::process::{
    CREATE_NO_WINDOW, PidVerifyResult, is_companion_serve_process, remove_pid_file_if_matches,
    stop_proxy_from_pid_files, verify_proxy_pid_process,
};

fn collect_repo_files(root: &Path, dir: &Path, out: &mut BTreeMap<String, PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("read_dir")
        .map(|r| r.expect("dir entry"))
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).expect("symlink_metadata");
        assert!(
            !meta.file_type().is_symlink(),
            "plugin directory must not contain symlinks: {}",
            path.display()
        );
        if meta.file_type().is_dir() {
            collect_repo_files(root, &path, out);
        } else {
            assert!(
                meta.file_type().is_file(),
                "plugin entry must be a regular file: {}",
                path.display()
            );
            let rel = path
                .strip_prefix(root)
                .expect("strip_prefix")
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(rel, path);
        }
    }
}

#[test]
fn embedded_plugin_bundle_matches_repo_plugin_dir_byte_for_byte() {
    let repo_plugin_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin");
    let mut disk_files = BTreeMap::new();
    collect_repo_files(&repo_plugin_dir, &repo_plugin_dir, &mut disk_files);

    assert_eq!(
        EMBEDDED_PLUGIN_FILES.len(),
        9,
        "expected exactly 9 embedded plugin files"
    );
    assert_eq!(
        EMBEDDED_PLUGIN_FILES.last().expect("non-empty").rel_path,
        "plugin.json",
        "plugin.json must be written last during staging"
    );
    assert!(
        EMBEDDED_PLUGIN_FILES
            .iter()
            .position(|f| f.rel_path == "mcp_config.json")
            .expect("mcp_config.json")
            < EMBEDDED_PLUGIN_FILES.len() - 1,
        "mcp_config.json must be written before plugin.json"
    );
    assert_eq!(
        disk_files.len(),
        EMBEDDED_PLUGIN_FILES.len(),
        "repo plugin/ file count drifted from EMBEDDED_PLUGIN_FILES: {:?}",
        disk_files.keys().collect::<Vec<_>>()
    );

    for entry in EMBEDDED_PLUGIN_FILES {
        let disk_path = disk_files
            .get(entry.rel_path)
            .unwrap_or_else(|| panic!("missing repo plugin file '{}'", entry.rel_path));
        let disk_bytes = fs::read(disk_path).expect("read disk plugin file");
        assert_eq!(
            disk_bytes,
            entry.content.as_bytes(),
            "embedded content drifted from disk for '{}'",
            entry.rel_path
        );
        #[cfg(unix)]
        if entry.executable {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(disk_path)
                .expect("metadata")
                .permissions()
                .mode();
            assert_ne!(
                mode & 0o111,
                0,
                "expected executable bit on '{}'",
                entry.rel_path
            );
        }
    }
}

#[test]
fn embedded_plugin_docs_enforce_open_source_copy_hygiene_and_ux_v2_contracts() {
    let find_embedded = |rel_path: &str| -> &'static str {
        EMBEDDED_PLUGIN_FILES
            .iter()
            .find(|f| f.rel_path == rel_path)
            .unwrap_or_else(|| panic!("missing embedded plugin file '{rel_path}'"))
            .content
    };

    // 1. Open-source copy hygiene: zero internal codenames, raw *-pa endpoints, or stale labels
    // across all user-facing plugin docs and JSON manifests.
    let forbidden_ci = [
        "cloudcode",
        "jetski",
        "-cloudcode-pa.googleapis.com",
        "-pa.googleapis.com",
        "restart required",
        "agy companion",
        "coming soon",
    ];
    for rel_path in [
        "README.md",
        "skills/companion/SKILL.md",
        "skills/lead-worker/SKILL.md",
        "skills/worker/SKILL.md",
        "plugin.json",
        "sidecars/proxy/sidecar.json",
    ] {
        let lower = find_embedded(rel_path).to_lowercase();
        for token in forbidden_ci {
            assert!(
                !lower.contains(token),
                "forbidden open-source hygiene token `{token}` found in embedded plugin/{rel_path}"
            );
        }
    }

    for doc_path in [
        "README.md",
        "skills/companion/SKILL.md",
        "skills/lead-worker/SKILL.md",
        "skills/worker/SKILL.md",
    ] {
        let lower = find_embedded(doc_path).to_lowercase();
        for token in [
            "0.0.3",
            "companion-ui-mcp",
            "ui-mcp",
            "mcp_config.json",
            "560px",
            "max-width: 560px",
            "/_api/",
        ] {
            assert!(
                !lower.contains(token),
                "stale legacy/internal token `{token}` found in embedded plugin/{doc_path}"
            );
        }
    }

    // 2. SKILL.md structural & v0.2.x capability contract (mirrors agy plugin validate + E2E R25/F10).
    let skill = find_embedded("skills/companion/SKILL.md");
    assert!(
        skill.len() <= 24_000,
        "embedded SKILL.md exceeds 24,000-byte budget ({} bytes)",
        skill.len()
    );
    assert!(
        skill.starts_with("---\n") || skill.starts_with("---\r\n"),
        "embedded SKILL.md must start with YAML frontmatter"
    );
    let mut parts = skill.splitn(3, "---");
    let _ = parts.next();
    let frontmatter = parts.next().expect("SKILL.md frontmatter block");
    assert!(
        frontmatter.lines().any(|l| l.trim() == "name: companion"),
        "SKILL.md frontmatter must declare `name: companion`"
    );
    assert!(
        frontmatter
            .lines()
            .any(|l| l.trim_start().starts_with("description:")),
        "SKILL.md frontmatter must declare `description:`"
    );
    assert!(
        skill.contains("sidecar://agy-companion/proxy/"),
        "embedded SKILL.md must document Sidecar Web UI link `sidecar://agy-companion/proxy/`"
    );
    let skill_lower = skill.to_lowercase();
    for capability in [
        "monitor",
        "usage",
        "settings",
        "enabled models",
        "antigravity plan",
        "codex",
        "ollama",
        "ai studio",
        "doctor",
        "models",
    ] {
        assert!(
            skill_lower.contains(capability),
            "embedded SKILL.md missing v0.2.x capability `{capability}`"
        );
    }

    // 2b. lead-worker SKILL.md structural & protocol contract.
    let lead_worker_skill = find_embedded("skills/lead-worker/SKILL.md");
    assert!(
        lead_worker_skill.len() <= 24_000,
        "embedded lead-worker SKILL.md exceeds 24,000-byte budget ({} bytes)",
        lead_worker_skill.len()
    );
    assert!(
        lead_worker_skill.starts_with("---\n") || lead_worker_skill.starts_with("---\r\n"),
        "embedded lead-worker SKILL.md must start with YAML frontmatter"
    );
    let mut lw_parts = lead_worker_skill.splitn(3, "---");
    let _ = lw_parts.next();
    let lw_frontmatter = lw_parts
        .next()
        .expect("lead-worker SKILL.md frontmatter block");
    assert!(
        lw_frontmatter
            .lines()
            .any(|l| l.trim() == "name: lead-worker"),
        "lead-worker SKILL.md frontmatter must declare `name: lead-worker`"
    );
    assert!(
        lw_frontmatter
            .lines()
            .any(|l| l.trim_start().starts_with("description:")),
        "lead-worker SKILL.md frontmatter must declare `description:`"
    );
    assert!(
        lw_frontmatter
            .lines()
            .any(|l| l.trim() == "disable-model-invocation: true"),
        "lead-worker SKILL.md frontmatter must declare `disable-model-invocation: true`"
    );
    for worker_ref in ["/worker", "skills/worker/SKILL.md"] {
        assert!(
            lead_worker_skill.contains(worker_ref),
            "embedded lead-worker SKILL.md must reference `{worker_ref}`"
        );
    }
    for invariant in [
        "[ACK ",
        "[REPORT",
        "[HOLD]",
        "[PASS]",
        "Publish Policy",
        "W2-001",
        "HANDOFF.md",
        "transcript.jsonl",
        "conversationId",
        "Replaces Lead:",
    ] {
        assert!(
            lead_worker_skill.contains(invariant),
            "embedded lead-worker SKILL.md missing core protocol invariant `{invariant}`"
        );
    }

    // 2c. worker SKILL.md structural & protocol contract.
    let worker_skill = find_embedded("skills/worker/SKILL.md");
    assert!(
        worker_skill.len() <= 24_000,
        "embedded worker SKILL.md exceeds 24,000-byte budget ({} bytes)",
        worker_skill.len()
    );
    assert!(
        worker_skill.starts_with("---\n") || worker_skill.starts_with("---\r\n"),
        "embedded worker SKILL.md must start with YAML frontmatter"
    );
    let mut w_parts = worker_skill.splitn(3, "---");
    let _ = w_parts.next();
    let w_frontmatter = w_parts.next().expect("worker SKILL.md frontmatter block");
    assert!(
        w_frontmatter.lines().any(|l| l.trim() == "name: worker"),
        "worker SKILL.md frontmatter must declare `name: worker`"
    );
    assert!(
        w_frontmatter
            .lines()
            .any(|l| l.trim_start().starts_with("description:")),
        "worker SKILL.md frontmatter must declare `description:`"
    );
    assert!(
        w_frontmatter
            .lines()
            .any(|l| l.trim() == "disable-model-invocation: true"),
        "worker SKILL.md frontmatter must declare `disable-model-invocation: true`"
    );
    for invariant in ["[ACK ", "[REPORT", "Publish Policy", "send_message"] {
        assert!(
            worker_skill.contains(invariant),
            "embedded worker SKILL.md missing core protocol invariant `{invariant}`"
        );
    }
    for shared in [
        "[TASK <ID>]",
        "[ACK <ID>]",
        "[PROGRESS <ID>]",
        "[REPORT <ID>]",
        "[HOLD <ID>]",
        "[PASS <ID>]",
        "[TAKEOVER]",
        "Reply To:",
        "[ACK ",
        "[PROGRESS ",
        "[REPORT",
        "[HOLD ",
        "[PASS ",
        "W1-001",
        "Scope Boundary",
        "Exclusive Locks",
        "Publish Policy",
        "send_message",
    ] {
        assert!(
            lead_worker_skill.contains(shared) && worker_skill.contains(shared),
            "lead-worker and worker SKILL.md drifted on shared protocol token `{shared}`"
        );
    }
    for (skill_name, skill_text) in [
        ("skills/lead-worker/SKILL.md", lead_worker_skill),
        ("skills/worker/SKILL.md", worker_skill),
    ] {
        assert!(
            skill_text.contains("provider_status"),
            "embedded {skill_name} must reference `provider_status`"
        );
        for removed in [
            "find_models",
            "recommended_max_concurrency",
            "invoke_subagent_model",
            "create_conversation_model_id",
            "dispatch.ls_hydrated",
        ] {
            assert!(
                !skill_text.contains(removed),
                "removed MCP field/tool `{removed}` must not appear in embedded {skill_name}"
            );
        }
    }

    // 3. plugin/README.md v0.2.x & install essentials.
    let readme = find_embedded("README.md");
    assert!(
        readme.starts_with("# Antigravity Companion"),
        "embedded plugin/README.md must start with `# Antigravity Companion`"
    );
    let readme_lower = readme.to_lowercase();
    for ux_term in [
        "monitor",
        "usage",
        "settings",
        "enabled models",
        "antigravity plan",
        "codex",
        "ollama",
        "ai studio",
        "npx -y agy-companion@latest install",
        "uninstall",
    ] {
        assert!(
            readme_lower.contains(ux_term),
            "embedded plugin/README.md missing v0.2.x / install term `{ux_term}`"
        );
    }

    // 4. Runtime protocol guard: run-companion.sh MUST retain MCP env-restore scrubbing.
    let launcher = find_embedded("scripts/run-companion.sh");
    assert!(
        launcher.contains("JETSKI_MCP_ENV_RESTORE_PREFIX")
            && launcher.contains("JETSKI_MCP_ENV_RESTORE_VARS"),
        "plugin/scripts/run-companion.sh must preserve runtime MCP env-restore scrubbing"
    );
}

#[test]
fn windows_manifest_generators_emit_direct_exe_json_without_bash() {
    let bin_path = Path::new(r"C:\Users\alice\AppData\Local\agy-companion\bin\agy-companion.exe");

    let sidecar_raw =
        render_windows_sidecar_config(bin_path).expect("render windows sidecar config");
    assert!(
        !sidecar_raw.contains("bash") && !sidecar_raw.contains("run-companion.sh"),
        "Windows sidecar.json must not reference bash: {sidecar_raw}"
    );
    let sidecar_json: serde_json::Value =
        serde_json::from_str(&sidecar_raw).expect("parse sidecar json");
    assert_eq!(
        sidecar_json.as_object().expect("sidecar object").len(),
        7,
        "Windows sidecar.json must contain only the 7 strict-valid schema keys: {sidecar_raw}"
    );
    assert_eq!(sidecar_json["has_web_ui"], serde_json::json!(true));
    assert_eq!(
        sidecar_json["ui_config"]["views"][0]["entrypoint"],
        "SIDECAR_UI_ENTRYPOINT_AUX_PANE"
    );
    assert!(
        sidecar_json.get("name").is_none(),
        "unknown field 'name' fails agy plugin validate --strict"
    );
    assert!(
        sidecar_json.get("health_check").is_none(),
        "unknown field 'health_check' fails agy plugin validate --strict"
    );
    assert_eq!(sidecar_json["command"], bin_path.to_string_lossy().as_ref());
    assert_eq!(
        sidecar_json["args"],
        serde_json::json!(["serve", "--adopt-running", "--auto-enable-launcher"])
    );
    assert_eq!(sidecar_json["restart_policy"], "on-failure");
    assert_eq!(sidecar_json["display_name"], "Antigravity Companion");
    assert_eq!(
        sidecar_json["description"],
        "Local loopback Gemini pass-through proxy with live session monitoring, usage analytics, and BYOM settings."
    );

    let versioned_bin_path =
        Path::new(r"C:\Users\alice\AppData\Local\agy-companion\bin\0.5.7-dev.0\agy-companion.exe");
    let mcp_raw = render_windows_mcp_config(versioned_bin_path).expect("render windows mcp config");
    assert!(
        !mcp_raw.contains("bash") && !mcp_raw.contains("run-companion.sh"),
        "Windows mcp_config.json must not reference bash: {mcp_raw}"
    );
    let mcp_json: serde_json::Value = serde_json::from_str(&mcp_raw).expect("parse mcp json");
    assert_eq!(
        mcp_json["mcpServers"]["mcp"]["command"],
        versioned_bin_path.to_string_lossy().as_ref()
    );
    assert_eq!(
        mcp_json["mcpServers"]["mcp"]["args"],
        serde_json::json!(["mcp"])
    );
}

#[test]
fn windows_manifest_generators_derive_from_embedded_json_and_preserve_future_fields() {
    let bin_path = Path::new(r"C:\Users\alice\AppData\Local\agy-companion\bin\agy-companion.exe");

    // 1. Live embedded manifest: every non-command field and post-wrapper arg must match verbatim.
    let embedded_sidecar: serde_json::Value = serde_json::from_str(
        EMBEDDED_PLUGIN_FILES
            .iter()
            .find(|f| f.rel_path == "sidecars/proxy/sidecar.json")
            .expect("embedded sidecar.json")
            .content,
    )
    .expect("parse embedded sidecar.json");
    let rendered_sidecar: serde_json::Value =
        serde_json::from_str(&render_windows_sidecar_config(bin_path).expect("render sidecar"))
            .expect("parse rendered sidecar");
    let expected_sidecar_args: Vec<serde_json::Value> = embedded_sidecar["args"]
        .as_array()
        .expect("embedded sidecar args")
        .iter()
        .skip(1)
        .cloned()
        .collect();
    assert_eq!(
        rendered_sidecar["args"],
        serde_json::Value::Array(expected_sidecar_args)
    );
    for (key, val) in embedded_sidecar
        .as_object()
        .expect("embedded sidecar object")
    {
        if key != "command" && key != "args" {
            assert_eq!(
                rendered_sidecar.get(key),
                Some(val),
                "Windows sidecar.json drifted on field '{key}'"
            );
        }
    }

    // 2. Synthetic future fields and extra args MUST flow through automatically without drift.
    let synthetic_sidecar = r#"{
      "command": "bash",
      "args": ["../../scripts/run-companion.sh", "serve", "--adopt-running", "--idle-shutdown-secs=900"],
      "restart_policy": "always",
      "display_name": "Updated Proxy Title",
      "description": "Updated description.",
      "timeout_secs": 45
    }"#;
    let patched_sidecar: serde_json::Value = serde_json::from_str(
        &patch_windows_sidecar_config_from_str(synthetic_sidecar, bin_path)
            .expect("patch synthetic sidecar"),
    )
    .expect("parse patched synthetic sidecar");
    assert_eq!(
        patched_sidecar["command"],
        bin_path.to_string_lossy().as_ref()
    );
    assert_eq!(
        patched_sidecar["args"],
        serde_json::json!(["serve", "--adopt-running", "--idle-shutdown-secs=900"])
    );
    assert_eq!(patched_sidecar["restart_policy"], "always");
    assert_eq!(patched_sidecar["display_name"], "Updated Proxy Title");
    assert_eq!(patched_sidecar["description"], "Updated description.");
    assert_eq!(patched_sidecar["timeout_secs"], 45);

    // 3. Malformed or non-wrapper manifests fail closed.
    let missing_wrapper = r#"{"command": "bash", "args": ["serve", "--adopt-running"]}"#;
    assert!(
        patch_windows_sidecar_config_from_str(missing_wrapper, bin_path).is_err(),
        "sidecar manifest without leading run-companion.sh wrapper must fail closed"
    );

    // 4. Live embedded mcp_config.json + synthetic future fields + fail-closed wrapper check.
    let versioned_bin =
        Path::new(r"C:\Users\alice\AppData\Local\agy-companion\bin\0.5.7-dev.0\agy-companion.exe");
    let embedded_mcp: serde_json::Value = serde_json::from_str(
        EMBEDDED_PLUGIN_FILES
            .iter()
            .find(|f| f.rel_path == "mcp_config.json")
            .expect("embedded mcp_config.json")
            .content,
    )
    .expect("parse embedded mcp_config.json");
    let rendered_mcp: serde_json::Value =
        serde_json::from_str(&render_windows_mcp_config(versioned_bin).expect("render mcp"))
            .expect("parse rendered mcp");
    let expected_mcp_args: Vec<serde_json::Value> = embedded_mcp["mcpServers"]["mcp"]["args"]
        .as_array()
        .expect("embedded mcp args")
        .iter()
        .skip(1)
        .cloned()
        .collect();
    assert_eq!(
        rendered_mcp["mcpServers"]["mcp"]["args"],
        serde_json::Value::Array(expected_mcp_args)
    );
    assert_eq!(
        rendered_mcp["mcpServers"]["mcp"]["command"],
        versioned_bin.to_string_lossy().as_ref()
    );

    let synthetic_mcp = r#"{
      "mcpServers": {
        "mcp": {
          "command": "bash",
          "args": ["scripts/run-companion.sh", "mcp", "--extra-flag"],
          "disabled": false
        }
      }
    }"#;
    let patched_mcp: serde_json::Value = serde_json::from_str(
        &patch_windows_mcp_config_from_str(synthetic_mcp, versioned_bin)
            .expect("patch synthetic mcp"),
    )
    .expect("parse patched synthetic mcp");
    assert_eq!(
        patched_mcp["mcpServers"]["mcp"]["command"],
        versioned_bin.to_string_lossy().as_ref()
    );
    assert_eq!(
        patched_mcp["mcpServers"]["mcp"]["args"],
        serde_json::json!(["mcp", "--extra-flag"])
    );
    assert_eq!(patched_mcp["mcpServers"]["mcp"]["disabled"], false);

    let missing_mcp_wrapper = r#"{"mcpServers":{"mcp":{"command":"bash","args":["mcp"]}}}"#;
    assert!(
        patch_windows_mcp_config_from_str(missing_mcp_wrapper, versioned_bin).is_err(),
        "mcp manifest without leading run-companion.sh wrapper must fail closed"
    );
}

#[test]
fn windows_shortcut_path_and_ps_script_escape_quotes_and_hide_console() {
    let app_data = Path::new(r"C:\Users\O'Brien\AppData\Roaming");
    let shortcut = resolve_windows_shortcut_path(app_data);
    assert!(
        shortcut.to_string_lossy().ends_with(WINDOWS_SHORTCUT_NAME),
        "shortcut path should end with {WINDOWS_SHORTCUT_NAME}: {}",
        shortcut.display()
    );

    let bin = Path::new(r"C:\Users\O'Brien\AppData\Local\agy-companion\bin\agy-companion.exe");
    let icon = Path::new(r"C:\Users\O'Brien\AppData\Local\Programs\Antigravity\Antigravity.exe");
    let script = render_windows_shortcut_ps_script(&shortcut, bin, Some(icon));
    assert!(script.contains("O''Brien"), "single quotes must be doubled");
    assert!(script.contains("$s.Arguments = 'launch'"));
    assert!(script.contains("$s.WindowStyle = 7"));
    assert!(script.contains("IconLocation"));
    assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);

    // PowerShell 5.1 treats Unicode single-quote variants as string delimiters too.
    for q in ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'] {
        let input = format!("a{q}b");
        let expected = format!("'a{q}{q}b'");
        assert_eq!(
            ps_single_quote(&input),
            expected,
            "PowerShell 5.1 quote U+{:04X} must be doubled",
            q as u32
        );
    }

    // Newline characters must be rejected before embedding paths in PowerShell scripts.
    assert!(reject_ps_path_newlines(bin).is_ok());
    assert!(reject_ps_path_newlines(Path::new("C:\\Users\\alice\nbad\\app.exe")).is_err());
    assert!(reject_ps_path_newlines(Path::new("C:\\Users\\alice\rbad\\app.exe")).is_err());
}

#[test]
fn is_companion_serve_process_handles_quoted_windows_cmdline_with_serve_in_dir_name() {
    assert!(!is_companion_serve_process(
        r"C:\Users\My serve dir\agy-companion.exe",
        r#""C:\Users\My serve dir\agy-companion.exe" doctor"#,
        ""
    ));
    assert!(is_companion_serve_process(
        r"C:\Users\My serve dir\agy-companion.exe",
        r#""C:\Users\My serve dir\agy-companion.exe" serve --adopt-running"#,
        ""
    ));
}

#[test]
fn is_companion_serve_process_requires_serve_as_first_arg_and_handles_quoted_nul_and_mixed_case_exe()
 {
    // 1. doctor with `serve` inside --config value (quoted Windows & unquoted Unix) -> false
    assert!(!is_companion_serve_process(
        r"C:\Users\Alice\agy-companion.exe",
        r#""C:\Users\Alice\agy-companion.exe" doctor --config="C:\Users\my serve dir\config.json""#,
        ""
    ));
    assert!(!is_companion_serve_process(
        "/Users/alice/agy-companion",
        "/Users/alice/agy-companion doctor --config=/tmp/my serve dir/config.json",
        ""
    ));

    // 2. doctor with flag value literally named `serve` -> false
    assert!(!is_companion_serve_process(
        "/Users/alice/agy-companion",
        "/Users/alice/agy-companion doctor --config serve",
        ""
    ));

    // 3. Windows case-mismatched quoted CommandLine -> false for doctor, true for serve
    assert!(!is_companion_serve_process(
        r"C:\Users\My serve dir\agy-companion.exe",
        r#""c:\users\my serve dir\agy-companion.exe" doctor"#,
        ""
    ));
    assert!(is_companion_serve_process(
        r"C:\Users\My serve dir\agy-companion.exe",
        r#""c:\users\my serve dir\agy-companion.exe" serve"#,
        ""
    ));

    // 4. Linux NUL-delimited symlinked argv[0] containing ` serve ` -> false for doctor, true for serve
    assert!(!is_companion_serve_process(
        "/private/tmp/my serve dir/agy-companion",
        "/tmp/my serve dir/agy-companion\0doctor\0",
        ""
    ));
    assert!(!is_companion_serve_process(
        "/private/tmp/my serve dir/agy-companion",
        "/tmp/my serve dir/agy-companion\0doctor\0--config\0serve\0",
        ""
    ));
    assert!(is_companion_serve_process(
        "/private/tmp/my serve dir/agy-companion",
        "/tmp/my serve dir/agy-companion\0serve\0",
        ""
    ));

    // 5. Mixed-case .Exe suffix -> true for serve
    assert!(is_companion_serve_process(
        r"C:\Users\Alice\agy-companion.Exe",
        r#""C:\Users\Alice\agy-companion.Exe" serve"#,
        ""
    ));

    // Non-ASCII UTF-8 basename must never panic during suffix check
    assert!(!is_companion_serve_process(
        "/tmp/😀a",
        "/tmp/😀a serve",
        ""
    ));

    // 6. Unquoted mismatched path containing ` serve ` and 1-arg Linux NUL cmdline -> false;
    //    8.3 Windows short path with companion basename -> true.
    assert!(!is_companion_serve_process(
        "/real/bin/agy-companion",
        "/tmp/my serve dir/agy-companion",
        ""
    ));
    assert!(!is_companion_serve_process(
        "/real/bin/agy-companion",
        "/tmp/my serve dir/agy-companion\0",
        ""
    ));
    assert!(!is_companion_serve_process(
        r"C:\real\agy-companion.exe",
        r"C:\Users\my serve dir\agy-companion.exe doctor",
        ""
    ));
    assert!(is_companion_serve_process(
        r"C:\Users\Jane Doe\AppData\Local\agy-companion\bin\agy-companion.exe",
        r"C:\Users\JANEDO~1\AppData\Local\agy-companion\bin\agy-companion.exe serve --port 4141",
        ""
    ));
}

#[test]
fn is_companion_serve_process_accepts_companion_and_rejects_unrelated_processes() {
    assert!(is_companion_serve_process(
        "/Users/alice/.local/share/agy-companion/bin/agy-companion",
        "/Users/alice/.local/share/agy-companion/bin/agy-companion serve --adopt-running --port 4141",
        "/Users/alice/.local/share/agy-companion/bin/agy-companion"
    ));
    assert!(is_companion_serve_process(
        "/Users/alice/My Folder/agy-companion",
        "/Users/alice/My Folder/agy-companion serve --port 4142",
        ""
    ));
    assert!(is_companion_serve_process(
        r"C:\Users\alice\AppData\Local\agy-companion\bin\agy-companion.exe",
        r"C:\Users\alice\AppData\Local\agy-companion\bin\agy-companion.exe serve --port 4141",
        ""
    ));
    assert!(is_companion_serve_process(
        r"C:\Users\alice\AppData\Local\agy-companion\bin\.agy-companion.old.1234.exe",
        r"C:\Users\alice\AppData\Local\agy-companion\bin\.agy-companion.old.1234.exe serve",
        ""
    ));

    // Unrelated processes mentioning agy-companion / serve in arguments MUST be rejected.
    assert!(!is_companion_serve_process(
        "/usr/bin/python3",
        "/usr/bin/python3 -c 'import time; # agy-companion serve; time.sleep(60)'",
        "/Users/alice/.local/share/agy-companion/bin/agy-companion"
    ));
    // Non-serve subcommand of agy-companion MUST be rejected.
    assert!(!is_companion_serve_process(
        "/Users/alice/.local/share/agy-companion/bin/agy-companion",
        "/Users/alice/.local/share/agy-companion/bin/agy-companion doctor",
        ""
    ));
    // PID sanity checks reject PID 0, PID 1, self PID, and overflow PIDs.
    for bad_pid in [0u32, 1u32, std::process::id(), (i32::MAX as u32) + 1] {
        let info = ProxyPidInfo {
            pid: bad_pid,
            port: 4141,
            version: "0.1.0".to_string(),
            started_at_ms: 0,
            binary_path: String::new(),
            control_token: None,
        };
        assert!(
            matches!(
                verify_proxy_pid_process(&info).expect("verify"),
                PidVerifyResult::UnrelatedProcess { .. }
            ),
            "bad PID {bad_pid} must be rejected as UnrelatedProcess"
        );
    }
}

#[tokio::test]
async fn select_fresh_install_port_falls_back_when_first_port_is_occupied_and_fails_when_exhausted()
{
    // Use two disjoint non-ephemeral loopback port ranges outside macOS (49152..=65535) and
    // Linux (32768..=60999) ephemeral pools, with zero drop-and-rebind windows (which can
    // otherwise race on macOS when a sibling test spawns a subprocess between socket() and
    // FIOCLEX and transiently holds the dropped listener fd).
    let mut exhausted: Option<(u16, TcpListener, TcpListener, TcpListener)> = None;
    for candidate in (24_200u16..26_000).step_by(3) {
        if let (Ok(e1), Ok(e2), Ok(e3)) = (
            TcpListener::bind((Ipv4Addr::LOCALHOST, candidate)),
            TcpListener::bind((Ipv4Addr::LOCALHOST, candidate + 1)),
            TcpListener::bind((Ipv4Addr::LOCALHOST, candidate + 2)),
        ) {
            exhausted = Some((candidate, e1, e2, e3));
            break;
        }
    }
    let (ex_base, e1, e2, e3) =
        exhausted.expect("contiguous non-ephemeral loopback range for exhaustion");

    // All 3 ports held -> exhausted range must fail closed.
    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
    assert!(
        select_fresh_install_port(&probe, ex_base, ex_base + 2, false)
            .await
            .is_err(),
        "exhausted port range must fail closed"
    );
    drop((e1, e2, e3));

    // Separate range for fallback: hold fb_base and fb_base+2 while never binding fb_base+1
    // in the test process, ensuring deterministic fallback to fb_base+1 with zero re-bind.
    let mut fallback: Option<(u16, TcpListener, TcpListener)> = None;
    for candidate in (26_000u16..29_000).step_by(3) {
        if let (Ok(f1), Ok(f3)) = (
            TcpListener::bind((Ipv4Addr::LOCALHOST, candidate)),
            TcpListener::bind((Ipv4Addr::LOCALHOST, candidate + 2)),
        ) && std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, candidate + 1)).is_err()
        {
            fallback = Some((candidate, f1, f3));
            break;
        }
    }
    let (fb_base, f1, f3) = fallback.expect("contiguous non-ephemeral loopback range for fallback");

    let (chosen, auto_selected) = select_fresh_install_port(&probe, fb_base, fb_base + 2, false)
        .await
        .expect("should select fallback port");
    assert_eq!((chosen, auto_selected), (fb_base + 1, true));
    drop((f1, f3));
}

#[test]
fn two_step_plugin_swap_writes_all_files_replaces_existing_and_leaves_zero_temp_dirs() {
    let tmp = TempDir::new().expect("tempdir");
    let plugins_root = tmp.path().join("plugins");
    fs::create_dir_all(&plugins_root).expect("mkdir plugins");
    let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);
    let stable_bin = tmp.path().join("bin").join(STABLE_BIN_NAME);
    let versioned_bin = tmp
        .path()
        .join("bin")
        .join(env!("CARGO_PKG_VERSION"))
        .join(STABLE_BIN_NAME);

    // Fresh swap
    let (stage1, guard1) =
        write_staged_plugin_dir(&plugins_root, &stable_bin, &versioned_bin).expect("stage1");
    let mut warnings = Vec::new();
    swap_plugin_dir_two_step(
        &plugins_root,
        &plugin_target,
        &stage1,
        guard1,
        &mut warnings,
    )
    .expect("fresh swap");
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert!(is_companion_plugin_dir(&plugin_target).expect("valid plugin"));

    // Upgrade swap over existing dir with extra old file -> old file gone, zero .stage./.backup leftovers
    let old_marker = plugin_target.join("stale_marker.txt");
    fs::write(&old_marker, "old").expect("write stale");
    let (stage2, guard2) =
        write_staged_plugin_dir(&plugins_root, &stable_bin, &versioned_bin).expect("stage2");
    swap_plugin_dir_two_step(
        &plugins_root,
        &plugin_target,
        &stage2,
        guard2,
        &mut warnings,
    )
    .expect("upgrade swap");
    assert!(!old_marker.exists(), "old plugin files must be replaced");
    assert!(is_companion_plugin_dir(&plugin_target).expect("still valid plugin"));

    let entries: Vec<String> = fs::read_dir(&plugins_root)
        .expect("read_dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries,
        vec![PLUGIN_DIR_NAME.to_string()],
        "no .stage. or .backup leftovers permitted"
    );
}

#[test]
fn is_companion_plugin_dir_rejects_foreign_and_symlink_manifests() {
    let tmp = TempDir::new().expect("tempdir");
    let foreign = tmp.path().join("foreign");
    fs::create_dir_all(&foreign).expect("mkdir");
    fs::write(
        foreign.join("plugin.json"),
        r#"{"name":"other-plugin","version":"1.0.0"}"#,
    )
    .expect("write");
    assert!(!is_companion_plugin_dir(&foreign).expect("foreign"));

    let missing = tmp.path().join("missing");
    fs::create_dir_all(&missing).expect("mkdir");
    assert!(!is_companion_plugin_dir(&missing).expect("missing"));

    #[cfg(unix)]
    {
        let sym_dir = tmp.path().join("sym_manifest");
        fs::create_dir_all(&sym_dir).expect("mkdir");
        let real_manifest = tmp.path().join("real.json");
        fs::write(
            &real_manifest,
            r#"{"name":"agy-companion","version":"0.1.0"}"#,
        )
        .expect("write real");
        std::os::unix::fs::symlink(&real_manifest, sym_dir.join("plugin.json")).expect("symlink");
        assert!(!is_companion_plugin_dir(&sym_dir).expect("symlink manifest rejected"));
    }
}

#[tokio::test]
async fn stop_proxy_from_pid_files_refuses_mismatched_port_and_preserves_pid_file() {
    let tmp = TempDir::new().expect("tempdir");
    let pid_path = tmp.path().join(PROXY_PID_FILENAME);
    let pid_info = ProxyPidInfo {
        pid: 99_999,
        port: 4142,
        version: "0.0.9".to_string(),
        started_at_ms: 1_700_000_000_000,
        binary_path: "/usr/local/bin/agy-companion".to_string(),
        control_token: None,
    };
    let encoded = serde_json::to_string_pretty(&pid_info).expect("serialize pid");
    fs::write(&pid_path, encoded).expect("write pid file");

    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
    let mut warnings = Vec::new();
    let (stopped, pid) = stop_proxy_from_pid_files(
        &probe,
        std::slice::from_ref(&pid_path),
        Some(4141),
        false,
        &mut warnings,
    )
    .await;
    assert!(!stopped, "mismatched port PID must not be stopped");
    assert_eq!(pid, None);
    assert!(
        pid_path.exists(),
        "mismatched-port proxy.pid must NOT be deleted"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("proxy.pid port 4142 does not match target listen_port 4141")),
        "expected port mismatch warning, got: {warnings:?}"
    );
}

#[test]
fn remove_pid_file_if_matches_respects_expected_pid_and_preserves_symlink() {
    let tmp = TempDir::new().expect("tempdir");
    let pid_path = tmp.path().join(PROXY_PID_FILENAME);

    let write_pid = |path: &Path, pid: u32| {
        let info = ProxyPidInfo {
            pid,
            port: 4141,
            version: "0.1.0".to_string(),
            started_at_ms: 1_700_000_000_000,
            binary_path: "/usr/local/bin/agy-companion".to_string(),
            control_token: None,
        };
        fs::write(path, serde_json::to_string_pretty(&info).expect("json")).expect("write pid");
    };

    // 1. Matching PID -> deletes proxy.pid.
    write_pid(&pid_path, 42_001);
    remove_pid_file_if_matches(&pid_path, 42_001);
    assert!(!pid_path.exists(), "matching proxy.pid should be deleted");

    // 2. Different PID (simulating standby takeover) -> preserves proxy.pid.
    write_pid(&pid_path, 42_002);
    remove_pid_file_if_matches(&pid_path, 42_001);
    assert!(
        pid_path.is_file(),
        "standby proxy.pid with newer PID must be preserved"
    );
    assert_eq!(
        read_proxy_pid(&pid_path).expect("read").expect("some").pid,
        42_002
    );

    // 3. Symlinked proxy.pid pointing to a matching target -> neither symlink nor target unlinked.
    #[cfg(unix)]
    {
        fs::remove_file(&pid_path).expect("clean regular pid");
        let real_target = tmp.path().join("real_target.pid");
        write_pid(&real_target, 42_001);
        std::os::unix::fs::symlink(&real_target, &pid_path).expect("symlink pid");

        remove_pid_file_if_matches(&pid_path, 42_001);
        assert!(
            fs::symlink_metadata(&pid_path)
                .expect("symlink metadata")
                .file_type()
                .is_symlink(),
            "symlinked proxy.pid must not be unlinked"
        );
        assert!(
            real_target.is_file(),
            "symlink target must not be followed or removed"
        );
    }
}

#[test]
fn swap_plugin_dir_two_step_rolls_back_on_directory_and_symlink_failure_and_rejects_non_dir() {
    let tmp = TempDir::new().expect("tempdir");

    // (a) Directory-upgrade rollback: missing stage_dir causes second rename to fail;
    //     backup_dir must be restored to plugin_target with zero .backup leftovers.
    {
        let plugins_root = tmp.path().join("dir_rollback");
        fs::create_dir_all(&plugins_root).expect("mkdir");
        let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);
        fs::create_dir_all(&plugin_target).expect("mkdir target");
        let sentinel = plugin_target.join("original.txt");
        fs::write(&sentinel, "KEEP_ORIGINAL\n").expect("write sentinel");

        let missing_stage = plugins_root.join(".agy-companion.stage.missing");
        let mut warnings = Vec::new();
        let res = swap_plugin_dir_two_step(
            &plugins_root,
            &plugin_target,
            &missing_stage,
            TempPathGuard::dir(missing_stage.clone()),
            &mut warnings,
        );
        assert!(res.is_err(), "swap with missing stage_dir must fail");
        assert_eq!(
            fs::read_to_string(&sentinel).expect("restored sentinel"),
            "KEEP_ORIGINAL\n"
        );
        let entries: Vec<String> = fs::read_dir(&plugins_root)
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries,
            vec![PLUGIN_DIR_NAME.to_string()],
            "rollback must leave zero .backup leftovers"
        );
    }

    // (b) Unix symlink-swap rollback: unlink_symlink succeeds, missing stage_dir fails rename;
    //     original symlink pointing to dev_target must be restored intact.
    #[cfg(unix)]
    {
        let plugins_root = tmp.path().join("sym_rollback");
        let dev_target = tmp.path().join("dev_target");
        fs::create_dir_all(&plugins_root).expect("mkdir");
        fs::create_dir_all(&dev_target).expect("mkdir dev");
        fs::write(dev_target.join("dev.txt"), "DEV_OK\n").expect("write dev");
        let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);
        std::os::unix::fs::symlink(&dev_target, &plugin_target).expect("symlink");

        let missing_stage = plugins_root.join(".agy-companion.stage.missing");
        let mut warnings = Vec::new();
        let res = swap_plugin_dir_two_step(
            &plugins_root,
            &plugin_target,
            &missing_stage,
            TempPathGuard::dir(missing_stage.clone()),
            &mut warnings,
        );
        assert!(
            res.is_err(),
            "symlink swap with missing stage_dir must fail"
        );
        assert!(
            fs::symlink_metadata(&plugin_target)
                .expect("restored symlink meta")
                .file_type()
                .is_symlink(),
            "original symlink must be restored on rollback"
        );
        assert_eq!(
            fs::read_link(&plugin_target).expect("read_link"),
            dev_target
        );
        assert_eq!(
            fs::read_to_string(dev_target.join("dev.txt")).expect("dev file"),
            "DEV_OK\n"
        );
    }

    // (c) Non-directory plugin_target rejection: regular file at plugin_target must be
    //     rejected with CliError::Install, untouched, and stage_dir cleaned up.
    {
        let plugins_root = tmp.path().join("non_dir");
        fs::create_dir_all(&plugins_root).expect("mkdir");
        let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);
        fs::write(&plugin_target, "NOT_A_DIR\n").expect("write file");

        let stable_bin = tmp.path().join("bin").join(STABLE_BIN_NAME);
        let versioned_bin = tmp
            .path()
            .join("bin")
            .join(env!("CARGO_PKG_VERSION"))
            .join(STABLE_BIN_NAME);
        let (stage_dir, stage_guard) =
            write_staged_plugin_dir(&plugins_root, &stable_bin, &versioned_bin).expect("stage");
        let mut warnings = Vec::new();
        let err = swap_plugin_dir_two_step(
            &plugins_root,
            &plugin_target,
            &stage_dir,
            stage_guard,
            &mut warnings,
        )
        .expect_err("non-directory plugin_target must be rejected");
        assert!(
            matches!(err, CliError::Install(_)),
            "expected CliError::Install, got: {err:?}"
        );
        assert_eq!(
            fs::read_to_string(&plugin_target).expect("file untouched"),
            "NOT_A_DIR\n"
        );
        assert!(
            !stage_dir.exists(),
            "stage_guard must clean up stage_dir on error"
        );
    }
}

#[test]
fn dir_safety_helpers_reject_symlinks_non_dirs_and_match_normalized_usage_dir_ancestry() {
    let tmp = TempDir::new().expect("tempdir");
    let real_dir = tmp.path().join("real_dir");
    fs::create_dir_all(&real_dir).expect("mkdir real_dir");
    let reg_file = tmp.path().join("not_a_dir");
    fs::write(&reg_file, "file\n").expect("write file");
    let missing_dir = tmp.path().join("does_not_exist");

    let mut warnings = Vec::new();
    assert_eq!(
        inspect_existing_dir(&real_dir, "bin directory", &mut warnings).expect("real"),
        ExistingDirSafety::SafeDir
    );
    assert_eq!(
        inspect_existing_dir(&missing_dir, "bin directory", &mut warnings).expect("missing"),
        ExistingDirSafety::NotFound
    );
    assert!(warnings.is_empty());

    assert_eq!(
        inspect_existing_dir(&reg_file, "bin directory", &mut warnings).expect("file"),
        ExistingDirSafety::Unsafe
    );
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("refusing to traverse symlinked/non-directory bin directory"));

    // usage_dir_under_dir normalizes trailing slashes and `.` segments.
    let base = tmp.path().join("sym_parent");
    assert!(usage_dir_under_dir(&base, &base));
    assert!(usage_dir_under_dir(
        &PathBuf::from(format!("{}/", base.display())),
        &base
    ));
    assert!(usage_dir_under_dir(&base.join("usage"), &base));
    assert!(usage_dir_under_dir(
        &PathBuf::from(format!("{}/usage/.", base.display())),
        &base
    ));
    assert!(!usage_dir_under_dir(
        &tmp.path().join("other").join("usage"),
        &base
    ));

    #[cfg(unix)]
    {
        let target_parent = tmp.path().join("target_parent");
        fs::create_dir_all(target_parent.join("child")).expect("mkdir target");
        let chain_root = tmp.path().join("chain_root");
        fs::create_dir_all(chain_root.join("a")).expect("mkdir a");
        std::os::unix::fs::symlink(&target_parent, chain_root.join("a").join("b"))
            .expect("symlink b");

        let mut chain_warnings = Vec::new();
        assert_eq!(
            inspect_non_symlink_rel_chain(
                &chain_root,
                &["a", "b", "child"],
                "sidecar data directory",
                &mut chain_warnings
            )
            .expect("chain check"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(chain_warnings.len(), 1);
        assert!(
            chain_warnings[0]
                .contains("refusing to traverse symlinked/non-directory sidecar data directory")
        );
    }
}

#[test]
fn inspect_gemini_subpath_chain_allows_symlinked_root_dir_and_rejects_unsafe_cases() {
    let tmp = TempDir::new().expect("tempdir");

    // 0. Empty / whitespace home path must fail closed before joining ".gemini".
    let mut warnings = Vec::new();
    for bad_home in [Path::new(""), Path::new("   ")] {
        assert!(
            inspect_gemini_subpath_chain(
                bad_home,
                &["config", "plugins"],
                "plugins root",
                &mut warnings
            )
            .is_err(),
            "home '{}' must be rejected fail-closed",
            bad_home.display()
        );
    }

    // 1. Missing ~/.gemini -> NotFound, no warnings.
    let missing_home = tmp.path().join("missing_home");
    fs::create_dir_all(&missing_home).expect("mkdir missing_home");
    assert_eq!(
        inspect_gemini_subpath_chain(
            &missing_home,
            &["config", "plugins"],
            "plugins root",
            &mut warnings
        )
        .expect("missing gemini"),
        ExistingDirSafety::NotFound
    );
    assert!(warnings.is_empty());

    // 2. Real ~/.gemini with real config/plugins -> SafeDir, no warnings.
    let real_home = tmp.path().join("real_home");
    fs::create_dir_all(real_home.join(".gemini/config/plugins")).expect("mkdir real plugins");
    assert_eq!(
        inspect_gemini_subpath_chain(
            &real_home,
            &["config", "plugins"],
            "plugins root",
            &mut warnings
        )
        .expect("real gemini"),
        ExistingDirSafety::SafeDir
    );
    assert!(warnings.is_empty());

    // 3. Regular file at ~/.gemini -> Unsafe + warning.
    let file_home = tmp.path().join("file_home");
    fs::create_dir_all(&file_home).expect("mkdir file_home");
    fs::write(file_home.join(".gemini"), "not a dir\n").expect("write .gemini file");
    assert_eq!(
        inspect_gemini_subpath_chain(
            &file_home,
            &["config", "plugins"],
            "plugins root",
            &mut warnings
        )
        .expect("file gemini"),
        ExistingDirSafety::Unsafe
    );
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("refusing to traverse symlinked/non-directory plugins root"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        // 4. Symlinked ~/.gemini -> existing real dir (missing subdirs -> NotFound, real subdirs -> SafeDir).
        let target_dir = tmp.path().join("relocated_gemini");
        fs::create_dir_all(&target_dir).expect("mkdir target_dir");
        let sym_home = tmp.path().join("sym_home");
        fs::create_dir_all(&sym_home).expect("mkdir sym_home");
        symlink(&target_dir, sym_home.join(".gemini")).expect("symlink .gemini");

        let mut sym_warnings = Vec::new();
        assert_eq!(
            inspect_gemini_subpath_chain(
                &sym_home,
                &["config", "plugins"],
                "plugins root",
                &mut sym_warnings
            )
            .expect("sym missing subdirs"),
            ExistingDirSafety::NotFound
        );
        assert!(sym_warnings.is_empty());

        ensure_non_symlink_dir(&sym_home.join(".gemini/config/plugins"), 0o755)
            .expect("ensure_non_symlink_dir creates config/plugins under symlinked .gemini");
        assert!(target_dir.join("config/plugins").is_dir());
        assert_eq!(
            inspect_gemini_subpath_chain(
                &sym_home,
                &["config", "plugins"],
                "plugins root",
                &mut sym_warnings
            )
            .expect("sym safe subdirs"),
            ExistingDirSafety::SafeDir
        );
        assert!(sym_warnings.is_empty());

        // 4b. Chained symlink ~/.gemini -> mid_link -> real dir -> SafeDir.
        let mid_link = tmp.path().join("mid_link");
        symlink(&target_dir, &mid_link).expect("symlink mid_link");
        let chain_home = tmp.path().join("chain_home");
        fs::create_dir_all(&chain_home).expect("mkdir chain_home");
        symlink(&mid_link, chain_home.join(".gemini")).expect("symlink chain .gemini");
        assert_eq!(
            inspect_gemini_subpath_chain(
                &chain_home,
                &["config", "plugins"],
                "plugins root",
                &mut sym_warnings
            )
            .expect("chained sym safe subdirs"),
            ExistingDirSafety::SafeDir
        );
        assert!(sym_warnings.is_empty());

        // 5. Symlinked intermediate (`config`) or leaf (`plugins`) beneath symlinked ~/.gemini -> Unsafe.
        let victim = tmp.path().join("victim");
        fs::create_dir_all(&victim).expect("mkdir victim");
        fs::remove_dir_all(target_dir.join("config/plugins")).expect("rm plugins");
        symlink(&victim, target_dir.join("config/plugins")).expect("symlink plugins");
        assert_eq!(
            inspect_gemini_subpath_chain(
                &sym_home,
                &["config", "plugins"],
                "plugins root",
                &mut sym_warnings
            )
            .expect("sym plugins"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(sym_warnings.len(), 1);

        fs::remove_dir_all(target_dir.join("config")).expect("rm config");
        symlink(&victim, target_dir.join("config")).expect("symlink config");
        sym_warnings.clear();
        assert_eq!(
            inspect_gemini_subpath_chain(
                &sym_home,
                &["config", "plugins"],
                "plugins root",
                &mut sym_warnings
            )
            .expect("sym config"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(sym_warnings.len(), 1);

        // 6. Dangling symlink ~/.gemini -> Unsafe.
        let dangling_home = tmp.path().join("dangling_home");
        fs::create_dir_all(&dangling_home).expect("mkdir dangling_home");
        symlink(
            tmp.path().join("does_not_exist"),
            dangling_home.join(".gemini"),
        )
        .expect("symlink dangling");
        sym_warnings.clear();
        assert_eq!(
            inspect_gemini_subpath_chain(
                &dangling_home,
                &["config", "plugins"],
                "plugins root",
                &mut sym_warnings
            )
            .expect("dangling gemini"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(sym_warnings.len(), 1);

        // 7. Symlink ~/.gemini -> regular file -> Unsafe.
        let file_target = tmp.path().join("regular_file");
        fs::write(&file_target, "data\n").expect("write regular_file");
        let file_sym_home = tmp.path().join("file_sym_home");
        fs::create_dir_all(&file_sym_home).expect("mkdir file_sym_home");
        symlink(&file_target, file_sym_home.join(".gemini")).expect("symlink file");
        sym_warnings.clear();
        assert_eq!(
            inspect_gemini_subpath_chain(
                &file_sym_home,
                &["config", "plugins"],
                "plugins root",
                &mut sym_warnings
            )
            .expect("file sym gemini"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(sym_warnings.len(), 1);

        // 8. Symlink loop ~/.gemini -> ~/.gemini -> Unsafe.
        let loop_home = tmp.path().join("loop_home");
        fs::create_dir_all(&loop_home).expect("mkdir loop_home");
        let loop_link = loop_home.join(".gemini");
        symlink(&loop_link, &loop_link).expect("symlink loop");
        sym_warnings.clear();
        assert_eq!(
            inspect_gemini_subpath_chain(
                &loop_home,
                &["config", "plugins"],
                "plugins root",
                &mut sym_warnings
            )
            .expect("loop gemini"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(sym_warnings.len(), 1);
    }
}

#[test]
fn files_have_identical_bytes_distinguishes_matching_differing_missing_symlink_and_fifo() {
    let tmp = TempDir::new().expect("tempdir");
    let file_a = tmp.path().join("bin_a");
    let file_b = tmp.path().join("bin_b");
    let file_c = tmp.path().join("bin_c");
    let missing = tmp.path().join("missing");

    // Multi-chunk (> 64 KiB) identical content
    let mut payload = vec![0x5Au8; 160 * 1024];
    payload[0] = 0x01;
    payload[160 * 1024 - 1] = 0xFE;
    fs::write(&file_a, &payload).expect("write a");
    fs::write(&file_b, &payload).expect("write b");
    assert!(files_have_identical_bytes(&file_a, &file_b));
    assert!(files_have_identical_bytes(&file_a, &file_a));

    // Same length, last byte differs (forces reading final chunk)
    let mut modified = payload.clone();
    modified[160 * 1024 - 1] = 0xFF;
    fs::write(&file_c, &modified).expect("write c");
    assert!(!files_have_identical_bytes(&file_a, &file_c));

    // Different length
    fs::write(&file_c, b"short").expect("write short");
    assert!(!files_have_identical_bytes(&file_a, &file_c));

    // Missing file
    assert!(!files_have_identical_bytes(&file_a, &missing));
    assert!(!files_have_identical_bytes(&missing, &file_a));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        use std::process::Command;

        // Symlinked destination pointing directly to `file_a` must return false (never followed).
        let link_to_a = tmp.path().join("link_to_a");
        symlink(&file_a, &link_to_a).expect("symlink to a");
        assert!(!files_have_identical_bytes(&file_a, &link_to_a));

        // Named pipe (FIFO) at either operand must return false immediately without blocking.
        let fifo_path = tmp.path().join("bin_fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo_path)
                .status()
                .expect("mkfifo")
                .success()
        );
        assert!(!files_have_identical_bytes(&file_a, &fifo_path));
        assert!(!files_have_identical_bytes(&fifo_path, &file_a));
    }
}

#[test]
fn classify_proxy_replacement_and_owner_verification_cover_same_version_paths() {
    let tmp = TempDir::new().expect("tempdir");
    let stable_bin = tmp.path().join("stable_bin");
    let other_bin = tmp.path().join("other_bin");
    fs::write(&stable_bin, b"bin").expect("write stable_bin");
    fs::write(&other_bin, b"other").expect("write other_bin");

    let pid_path = tmp.path().join(PROXY_PID_FILENAME);
    let pid_candidates = vec![pid_path.clone()];
    let port = 45_123;

    // 1. Version mismatch always triggers replacement.
    assert_eq!(
        classify_proxy_replacement("0.1.0", "0.1.1", false, &stable_bin, port, &pid_candidates),
        Some(ProxyReplaceReason::VersionMismatch)
    );

    // 2. Binary bytes changed triggers replacement at same version.
    assert_eq!(
        classify_proxy_replacement("0.1.1", "0.1.1", true, &stable_bin, port, &pid_candidates),
        Some(ProxyReplaceReason::BinaryUpdated)
    );

    // 3. No proxy.pid at same version without binary_changed -> keep running.
    assert_eq!(
        classify_proxy_replacement("0.1.1", "0.1.1", false, &stable_bin, port, &pid_candidates),
        None
    );

    let write_pid_json = |info: &ProxyPidInfo| {
        fs::write(&pid_path, serde_json::to_vec(info).expect("serialize pid"))
            .expect("write pid file");
    };

    // 4. Matching binary_path + fresh started_at_ms -> keep running.
    let fresh_pid = ProxyPidInfo {
        pid: std::process::id(),
        port,
        version: "0.1.1".to_string(),
        started_at_ms: u64::MAX,
        binary_path: stable_bin.display().to_string(),
        control_token: None,
    };
    write_pid_json(&fresh_pid);
    assert_eq!(
        classify_proxy_replacement("0.1.1", "0.1.1", false, &stable_bin, port, &pid_candidates),
        None
    );

    // 5. Legacy/relocated binary_path in proxy.pid triggers replacement.
    let relocated_pid = ProxyPidInfo {
        binary_path: other_bin.display().to_string(),
        ..fresh_pid.clone()
    };
    write_pid_json(&relocated_pid);
    assert_eq!(
        classify_proxy_replacement("0.1.1", "0.1.1", false, &stable_bin, port, &pid_candidates),
        Some(ProxyReplaceReason::BinaryPathChanged)
    );

    // 6. Proxy started strictly before stable_bin mtime triggers replacement (e.g. after --no-start-proxy).
    let older_pid = ProxyPidInfo {
        started_at_ms: 1,
        ..fresh_pid.clone()
    };
    write_pid_json(&older_pid);
    assert_eq!(
        classify_proxy_replacement("0.1.1", "0.1.1", false, &stable_bin, port, &pid_candidates),
        Some(ProxyReplaceReason::BinaryNewerThanProxy)
    );

    // 7. Missing/zero started_at_ms (legacy PID format) does NOT falsely trigger mtime restart.
    let zero_ts_pid = ProxyPidInfo {
        started_at_ms: 0,
        ..fresh_pid
    };
    write_pid_json(&zero_ts_pid);
    assert_eq!(
        classify_proxy_replacement("0.1.1", "0.1.1", false, &stable_bin, port, &pid_candidates),
        None
    );

    // 8. Same-version replacement owner verification rejects port-hijacking PID or exited child.
    #[cfg(unix)]
    {
        use std::process::{Child, Command};

        struct KillOnDrop(Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let mut child = KillOnDrop(
            Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .expect("spawn sleep"),
        );
        let child_pid = child.0.id();

        let hijacked = ProxyPidInfo {
            pid: child_pid.saturating_add(1),
            port,
            version: "0.1.1".to_string(),
            started_at_ms: u64::MAX,
            binary_path: stable_bin.display().to_string(),
            control_token: None,
        };
        write_pid_json(&hijacked);
        assert!(
            !verify_same_version_replacement_owner(&mut child.0, &pid_path, port),
            "different PID in proxy.pid must fail ownership check"
        );

        let owned = ProxyPidInfo {
            pid: child_pid,
            ..hijacked
        };
        write_pid_json(&owned);
        assert!(
            verify_same_version_replacement_owner(&mut child.0, &pid_path, port),
            "live child matching proxy.pid must pass ownership check"
        );

        let _ = child.0.kill();
        let _ = child.0.wait();
        assert!(
            !verify_same_version_replacement_owner(&mut child.0, &pid_path, port),
            "exited child must fail ownership check"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ensure_installed_proxy_running_skips_up_to_date_and_warns_accurately_on_same_version_restart()
 {
    use axum::Router;
    use axum::routing::get;
    use companion_proxy::HealthResponse;

    let version = env!("CARGO_PKG_VERSION");
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind mock health server");
    let port = listener.local_addr().expect("local addr").port();
    let app = Router::new().route(
        "/health",
        get(move || async move { axum::Json(HealthResponse::ok(version).with_role("bootstrap")) }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tempdir");
    let stable_bin = tmp.path().join(STABLE_BIN_NAME);
    let legacy_bin = tmp.path().join("legacy_bin");
    let cfg_path = tmp.path().join("config.json");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&data_dir).expect("mkdir data");
    fs::write(&stable_bin, b"bin").expect("write stable_bin");
    fs::write(&legacy_bin, b"legacy").expect("write legacy_bin");
    let pid_path = data_dir.join(PROXY_PID_FILENAME);

    let probe = LoopbackProxyClient::new(
        std::time::Duration::from_secs(2),
        std::time::Duration::from_secs(2),
    )
    .expect("probe client");

    let write_pid_json = |info: &ProxyPidInfo| {
        fs::write(&pid_path, serde_json::to_vec(info).expect("serialize pid"))
            .expect("write pid file");
    };

    // (a) Up-to-date binary_path + fresh started_at_ms -> skips restart cleanly.
    write_pid_json(&ProxyPidInfo {
        pid: u32::MAX,
        port,
        version: version.to_string(),
        started_at_ms: u64::MAX,
        binary_path: stable_bin.display().to_string(),
        control_token: None,
    });
    let mut warnings = Vec::new();
    let outcome = ensure_installed_proxy_running(
        &InstallProxyContext {
            probe: &probe,
            stable_bin: &stable_bin,
            config_path: &cfg_path,
            data_dir: &data_dir,
            runtime_data_dir: &data_dir,
            listen_port: port,
            version,
            binary_changed: false,
        },
        &mut warnings,
    )
    .await
    .expect("ensure running up-to-date");
    assert!(!outcome.started && !outcome.replaced);
    assert_eq!(outcome.version.as_deref(), Some(version));
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");

    // (b) binary_changed == true with unverified PID -> enters stop path and emits accurate same-version warning.
    let mut warnings_updated = Vec::new();
    let outcome_updated = ensure_installed_proxy_running(
        &InstallProxyContext {
            probe: &probe,
            stable_bin: &stable_bin,
            config_path: &cfg_path,
            data_dir: &data_dir,
            runtime_data_dir: &data_dir,
            listen_port: port,
            version,
            binary_changed: true,
        },
        &mut warnings_updated,
    )
    .await
    .expect("ensure running updated");
    assert!(!outcome_updated.started && !outcome_updated.replaced);
    assert!(
        warnings_updated
            .iter()
            .any(|w| w.contains("updated binary at version") && !w.contains("has version")),
        "expected accurate updated-binary warning, got {warnings_updated:?}"
    );

    // (c) Relocated binary_path in proxy.pid (binary_changed == false) -> enters stop path with relocated warning.
    write_pid_json(&ProxyPidInfo {
        pid: u32::MAX,
        port,
        version: version.to_string(),
        started_at_ms: u64::MAX,
        binary_path: legacy_bin.display().to_string(),
        control_token: None,
    });
    let mut warnings_relocated = Vec::new();
    let _ = ensure_installed_proxy_running(
        &InstallProxyContext {
            probe: &probe,
            stable_bin: &stable_bin,
            config_path: &cfg_path,
            data_dir: &data_dir,
            runtime_data_dir: &data_dir,
            listen_port: port,
            version,
            binary_changed: false,
        },
        &mut warnings_relocated,
    )
    .await
    .expect("ensure running relocated");
    assert!(
        warnings_relocated
            .iter()
            .any(|w| w.contains("relocated binary path at version") && !w.contains("has version")),
        "expected accurate relocated-binary warning, got {warnings_relocated:?}"
    );

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn install_proxy_handoff_captures_and_reregisters_live_entries_skipping_dead() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    use companion_providers::probe_client::{
        PROXY_CONTROL_TOKEN_HEADER, WatchClientKind, WatchEntry, WatchPidRequest, WatchPidResponse,
        WatchPidsResponse,
    };

    let tmp = TempDir::new().expect("tempdir");
    let pid_path = tmp.path().join(PROXY_PID_FILENAME);
    let self_pid = std::process::id();
    let self_identity = crate::process::snapshot_watched_process(self_pid).expect("snapshot self");
    let dead_pid = u32::MAX - 1;

    let old_tok = crate::daemon::generate_control_token().expect("old tok");
    let old_tok_expected = old_tok.expose().to_string();
    let old_listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind old proxy");
    let port = old_listener.local_addr().expect("old addr").port();

    let prepare_handoff_called = Arc::new(AtomicBool::new(false));
    let prepare_handoff_flag = Arc::clone(&prepare_handoff_called);
    let old_tok_handler = old_tok_expected.clone();
    let expected_start_token = self_identity.start_token.clone();
    let old_app = Router::new()
        .route(
            "/_internal/watch-pids",
            get(move |headers: HeaderMap| {
                let tok = old_tok_handler.clone();
                let start_token = expected_start_token.clone();
                async move {
                    let got = headers
                        .get(PROXY_CONTROL_TOKEN_HEADER)
                        .and_then(|v| v.to_str().ok());
                    assert_eq!(got, Some(tok.as_str()));
                    axum::Json(WatchPidsResponse {
                        ok: true,
                        proxy_version: "0.1.0".to_string(),
                        port,
                        ever_watched: true,
                        entries: vec![
                            WatchEntry {
                                pid: dead_pid,
                                start_token: Some("dead-tok".to_string()),
                                kind: WatchClientKind::Cli,
                                registered_at_ms: 1,
                            },
                            WatchEntry {
                                pid: self_pid,
                                start_token: Some("recycled-mismatched-tok".to_string()),
                                kind: WatchClientKind::Cli,
                                registered_at_ms: 2,
                            },
                            WatchEntry {
                                pid: self_pid,
                                start_token,
                                kind: WatchClientKind::CliHub,
                                registered_at_ms: 3,
                            },
                        ],
                    })
                }
            }),
        )
        .route(
            "/_internal/prepare-handoff",
            post(move || {
                let flag = Arc::clone(&prepare_handoff_flag);
                async move {
                    flag.store(true, Ordering::SeqCst);
                    StatusCode::SERVICE_UNAVAILABLE
                }
            }),
        );
    let old_server = tokio::spawn(async move {
        let _ = axum::serve(old_listener, old_app).await;
    });
    tokio::task::yield_now().await;

    let _old_guard = crate::daemon::write_proxy_pid(
        &pid_path,
        &ProxyPidInfo::for_current_process(port).with_control_token(old_tok),
    )
    .expect("write old pid");

    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe");
    let captured = super::proxy::capture_surviving_watch_entries(
        &probe,
        std::slice::from_ref(&pid_path),
        port,
    )
    .await;
    assert!(
        !prepare_handoff_called.load(Ordering::SeqCst),
        "install proxy capture must use GET /_internal/watch-pids, never freeze via prepare-handoff"
    );
    assert_eq!(captured.len(), 3);
    old_server.abort();

    // Simulate replacement proxy listening on a port with a fresh control token.
    let new_tok = crate::daemon::generate_control_token().expect("new tok");
    let new_tok_expected = new_tok.expose().to_string();
    let new_listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind new proxy");
    let new_port = new_listener.local_addr().expect("new addr").port();
    let registered: Arc<Mutex<Vec<(String, WatchPidRequest)>>> = Arc::new(Mutex::new(Vec::new()));
    let registered_clone = Arc::clone(&registered);
    let new_app = Router::new().route(
        "/_internal/watch-pid",
        post(move |headers: HeaderMap, body: String| {
            let reg = Arc::clone(&registered_clone);
            async move {
                let tok = headers
                    .get(PROXY_CONTROL_TOKEN_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                let parsed: WatchPidRequest = serde_json::from_str(&body).unwrap();
                let pid = parsed.pid;
                reg.lock().unwrap().push((tok, parsed));
                axum::Json(WatchPidResponse {
                    ok: true,
                    pid,
                    watched_count: 1,
                    proxy_version: "0.2.0".to_string(),
                    port: new_port,
                })
            }
        }),
    );
    let new_server = tokio::spawn(async move {
        let _ = axum::serve(new_listener, new_app).await;
    });
    tokio::task::yield_now().await;

    let _new_guard = crate::daemon::write_proxy_pid(
        &pid_path,
        &ProxyPidInfo::for_current_process(new_port).with_control_token(new_tok),
    )
    .expect("write new pid");

    super::proxy::reregister_surviving_watch_entries(&probe, &pid_path, new_port, &captured).await;
    let items = registered.lock().unwrap().clone();
    assert_eq!(
        items.len(),
        1,
        "dead PID and recycled start_token mismatch must be skipped cleanly"
    );
    assert_eq!(items[0].0, new_tok_expected);
    assert_eq!(items[0].1.pid, self_pid);
    assert_eq!(items[0].1.kind, Some(WatchClientKind::CliHub));
    assert_eq!(items[0].1.start_token, self_identity.start_token);
    new_server.abort();
}

#[test]
fn resolve_install_channel_follows_precedence_including_direct_local_and_clears_etag() {
    use companion_core::{
        CheckBackoffKind, InstallChannel, LastUpgradeRecord, UpdateState, UpgradeOutcome,
    };

    use super::{next_update_state, resolve_install_channel};

    // 1. Explicit CLI flag wins over everything (including Direct and Local).
    assert_eq!(
        resolve_install_channel(
            Some(InstallChannel::Direct),
            Some("uvx"),
            Some(Path::new(
                "/home/u/.cache/uv/archive-v0/abc/bin/agy-companion"
            )),
            Some("/home/u/.cache/uv/cache/archive-v0/abc"),
            Some("/usr/local/bin/npm"),
            Some(InstallChannel::Uvx),
        ),
        InstallChannel::Direct
    );
    assert_eq!(
        resolve_install_channel(
            Some(InstallChannel::Local),
            Some("npx"),
            None,
            None,
            None,
            Some(InstallChannel::Npx),
        ),
        InstallChannel::Local
    );

    // 2. Valid env var (case-insensitive) wins over uvx path detection and persisted state.
    assert_eq!(
        resolve_install_channel(
            None,
            Some("NPX"),
            Some(Path::new(
                r"C:\Users\u\AppData\Local\uv\cache\archive-v0\abc\agy-companion.exe"
            )),
            None,
            None,
            Some(InstallChannel::Uvx),
        ),
        InstallChannel::Npx
    );
    assert_eq!(
        resolve_install_channel(None, Some("UvX"), None, None, None, None),
        InstallChannel::Uvx
    );
    assert_eq!(
        resolve_install_channel(None, Some("LOCAL"), None, None, None, None),
        InstallChannel::Local
    );
    assert_eq!(
        resolve_install_channel(None, Some("direct"), None, None, None, None),
        InstallChannel::Direct
    );

    // 3. Invalid/empty env var falls through to uvx path detection.
    assert_eq!(
        resolve_install_channel(
            None,
            Some("invalid"),
            Some(Path::new(
                "/Users/u/.cache/uv/archive-v0/xyz/bin/agy-companion"
            )),
            None,
            None,
            None,
        ),
        InstallChannel::Uvx
    );
    assert_eq!(
        resolve_install_channel(
            None,
            Some("  "),
            None,
            Some(r"C:\Users\u\AppData\Local\uv\cache\archive-v0\xyz"),
            None,
            None,
        ),
        InstallChannel::Uvx
    );

    // 4. Persisted/recovered channel wins over runtime inference fallback.
    assert_eq!(
        resolve_install_channel(
            None,
            None,
            Some(Path::new("/repo/target/debug/agy-companion")),
            None,
            None,
            Some(InstallChannel::Uvx),
        ),
        InstallChannel::Uvx
    );

    // 5. Runtime inference fallback: target/{debug,release} -> Local, _npx/npm_execpath -> Npx,
    //    neutral path -> Direct (never blindly Npx).
    assert_eq!(
        resolve_install_channel(
            None,
            None,
            Some(Path::new("/repo/target/debug/agy-companion")),
            None,
            None,
            None,
        ),
        InstallChannel::Local
    );
    assert_eq!(
        resolve_install_channel(
            None,
            None,
            Some(Path::new("/home/u/.npm/_npx/123/bin/agy-companion")),
            None,
            None,
            None,
        ),
        InstallChannel::Npx
    );
    assert_eq!(
        resolve_install_channel(
            None,
            None,
            Some(Path::new("/usr/local/bin/agy-companion")),
            None,
            None,
            None,
        ),
        InstallChannel::Direct
    );

    // next_update_state preserves cache on same channel, clears cache + etag/etag_channel + backoff
    // (keeping last_upgrade) on channel switch.
    let seeded = UpdateState {
        checked_at_ms: Some(12345),
        next_due_at_ms: Some(99999),
        latest_version: Some("0.2.0".to_string()),
        etag: Some("\"pypi-e1\"".to_string()),
        etag_channel: Some(InstallChannel::Uvx),
        last_attempt_at_ms: Some(12345),
        backoff_until_ms: Some(55555),
        backoff_kind: Some(CheckBackoffKind::TransientOffline),
        consecutive_errors: 2,
        last_check_error: Some("offline".to_string()),
        last_upgrade: Some(LastUpgradeRecord {
            target_version: "0.1.2".to_string(),
            started_at_ms: 100,
            finished_at_ms: Some(200),
            outcome: UpgradeOutcome::Succeeded,
            error: None,
        }),
        ..UpdateState::new(InstallChannel::Uvx)
    };
    assert_eq!(
        next_update_state(Some(seeded.clone()), InstallChannel::Uvx),
        seeded
    );
    let switched = next_update_state(Some(seeded.clone()), InstallChannel::Npx);
    assert_eq!(switched.install_channel, InstallChannel::Npx);
    assert_eq!(switched.checked_at_ms, None);
    assert_eq!(switched.next_due_at_ms, None);
    assert_eq!(switched.latest_version, None);
    assert_eq!(switched.etag, None);
    assert_eq!(switched.etag_channel, None);
    assert_eq!(switched.last_attempt_at_ms, None);
    assert_eq!(switched.backoff_until_ms, None);
    assert_eq!(switched.backoff_kind, None);
    assert_eq!(switched.consecutive_errors, 0);
    assert_eq!(switched.last_check_error, None);
    assert_eq!(switched.last_upgrade, seeded.last_upgrade);
}

#[cfg(unix)]
#[test]
fn run_companion_sh_preserves_parent_hybrid_active_across_env_scrub() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let tmp = TempDir::new().expect("tempdir");
    let fake_bin = tmp.path().join("fake-agy-companion");
    fs::write(
        &fake_bin,
        "#!/usr/bin/env bash\n\
         printf 'CLOUD_CODE_URL=%s\\n' \"${CLOUD_CODE_URL-<UNSET>}\"\n\
         printf 'AGY_COMPANION_HOOK_ACTIVE=%s\\n' \"${AGY_COMPANION_HOOK_ACTIVE-<UNSET>}\"\n\
         printf 'AGY_COMPANION_PARENT_HYBRID_ACTIVE=%s\\n' \"${AGY_COMPANION_PARENT_HYBRID_ACTIVE-<UNSET>}\"\n",
    )
    .expect("write fake bin");
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).expect("chmod fake bin");

    let launcher_script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/scripts/run-companion.sh");
    assert!(
        launcher_script.is_file(),
        "launcher script missing at {}",
        launcher_script.display()
    );

    let run_case = |envs: &[(&str, &str)]| -> String {
        let mut cmd = Command::new("bash");
        cmd.arg(&launcher_script)
            .env_remove("CLOUD_CODE_URL")
            .env_remove("GOOGLE_GEMINI_BASE_URL")
            .env_remove("AGY_COMPANION_HOOK_ACTIVE")
            .env_remove("AGY_COMPANION_PARENT_HYBRID_ACTIVE")
            .env_remove("AGY_COMPANION_INJECTED_URL")
            .env_remove("JETSKI_MCP_ENV_RESTORE_PREFIX")
            .env_remove("JETSKI_MCP_ENV_RESTORE_VARS")
            .env("AGY_COMPANION_BIN", &fake_bin);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("run launcher");
        assert!(
            out.status.success(),
            "launcher failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("utf8 stdout")
    };

    // 1. Loopback CLOUD_CODE_URL -> scrubbed, AGY_COMPANION_PARENT_HYBRID_ACTIVE=1
    for loopback in [
        "http://127.0.0.1:4141",
        "  http://localhost:4242/  ",
        "HTTP://LOCALHOST:65535/v1",
    ] {
        let out = run_case(&[("CLOUD_CODE_URL", loopback)]);
        assert!(
            out.contains("CLOUD_CODE_URL=<UNSET>\n"),
            "CLOUD_CODE_URL must be scrubbed for {loopback}: {out}"
        );
        assert!(
            out.contains("AGY_COMPANION_PARENT_HYBRID_ACTIVE=1\n"),
            "expected PARENT_HYBRID_ACTIVE=1 for {loopback}: {out}"
        );
    }

    // 2. HOOK_ACTIVE=1 without CLOUD_CODE_URL -> scrubbed, PARENT_HYBRID_ACTIVE=1
    let out_hook = run_case(&[("AGY_COMPANION_HOOK_ACTIVE", "1")]);
    assert!(out_hook.contains("AGY_COMPANION_HOOK_ACTIVE=<UNSET>\n"));
    assert!(out_hook.contains("AGY_COMPANION_PARENT_HYBRID_ACTIVE=1\n"));

    // 3. Existing PARENT_HYBRID_ACTIVE=1 without CLOUD_CODE_URL -> preserved
    let out_parent = run_case(&[("AGY_COMPANION_PARENT_HYBRID_ACTIVE", "1")]);
    assert!(out_parent.contains("AGY_COMPANION_PARENT_HYBRID_ACTIVE=1\n"));

    // 4. Day-0 unset -> PARENT_HYBRID_ACTIVE remains unset
    let out_day0 = run_case(&[]);
    assert!(out_day0.contains("AGY_COMPANION_PARENT_HYBRID_ACTIVE=<UNSET>\n"));

    // 5. Non-loopback or invalid CLOUD_CODE_URL overrides HOOK_ACTIVE=1 and stale PARENT_HYBRID_ACTIVE=1
    for non_loopback in [
        "https://cloudcode-pa.googleapis.com",
        "https://127.0.0.1:4141",
        "http://127.0.0.1:0",
        "http://127.0.0.1:65536",
        "http://user:pass@127.0.0.1:4141",
        "http://127.0.0.1:4141@evil.example",
    ] {
        let out = run_case(&[
            ("CLOUD_CODE_URL", non_loopback),
            ("AGY_COMPANION_HOOK_ACTIVE", "1"),
            ("AGY_COMPANION_PARENT_HYBRID_ACTIVE", "1"),
        ]);
        assert!(
            out.contains("CLOUD_CODE_URL=<UNSET>\n"),
            "CLOUD_CODE_URL must be scrubbed for {non_loopback}: {out}"
        );
        assert!(
            out.contains("AGY_COMPANION_PARENT_HYBRID_ACTIVE=<UNSET>\n"),
            "non-loopback {non_loopback} must unset stale PARENT_HYBRID_ACTIVE: {out}"
        );
    }
}

#[cfg(unix)]
#[test]
fn run_companion_sh_mcp_subcommand_emits_zero_stdout_before_exec() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let tmp = TempDir::new().expect("tempdir");
    let fake_bin = tmp.path().join("fake-agy-companion");
    fs::write(
        &fake_bin,
        "#!/usr/bin/env bash\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"args\":\"%s\"}\\n' \"$*\"\n",
    )
    .expect("write fake bin");
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).expect("chmod fake bin");

    // Create a staged plugin copy outside the repo checkout so Step 2 (target/{debug,release})
    // is bypassed and Step 3 (cached .version mismatch log_info) + Step 4 ($PATH) are exercised too.
    let staged_plugin = tmp.path().join("plugin");
    fs::create_dir_all(staged_plugin.join("scripts")).expect("mkdir scripts");
    let launcher_src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/scripts/run-companion.sh");
    let manifest_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/plugin.json");
    let staged_launcher = staged_plugin.join("scripts").join("run-companion.sh");
    fs::copy(&launcher_src, &staged_launcher).expect("copy launcher");
    fs::copy(&manifest_src, staged_plugin.join("plugin.json")).expect("copy plugin.json");
    fs::set_permissions(&staged_launcher, fs::Permissions::from_mode(0o755))
        .expect("chmod staged launcher");

    // Case 1: direct AGY_COMPANION_BIN override
    let out1 = Command::new("bash")
        .arg(&staged_launcher)
        .arg("mcp")
        .env("AGY_COMPANION_BIN", &fake_bin)
        .output()
        .expect("run launcher override");
    assert!(out1.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out1.stdout),
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"args\":\"mcp\"}\n",
        "run-companion.sh must emit 0 bytes to stdout before exec"
    );

    // Case 2: stale cached .version triggers log_info (must go to stderr) + $PATH fallback
    let xdg_data = tmp.path().join("xdg_data");
    let cache_bin_dir = xdg_data.join("agy-companion").join("bin");
    let path_dir = tmp.path().join("path_bin");
    fs::create_dir_all(&cache_bin_dir).expect("mkdir cache_bin");
    fs::create_dir_all(&path_dir).expect("mkdir path_dir");
    fs::copy(&fake_bin, cache_bin_dir.join("agy-companion")).expect("copy cached bin");
    fs::set_permissions(
        cache_bin_dir.join("agy-companion"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("chmod cached bin");
    fs::write(cache_bin_dir.join(".version"), "0.0.1-stale\n").expect("write stale .version");
    fs::copy(&fake_bin, path_dir.join("agy-companion")).expect("copy path bin");
    fs::set_permissions(
        path_dir.join("agy-companion"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("chmod path bin");

    let out2 = Command::new("bash")
        .arg(&staged_launcher)
        .arg("mcp")
        .env_remove("AGY_COMPANION_BIN")
        .env_remove("ANTIGRAVITY_EXECUTABLE_DATA_DIR")
        .env("HOME", tmp.path())
        .env("XDG_DATA_HOME", &xdg_data)
        .env("PATH", format!("{}:/usr/bin:/bin", path_dir.display()))
        .output()
        .expect("run launcher fallback");
    assert!(out2.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out2.stdout),
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"args\":\"mcp\"}\n",
        "stale cache log_info must go to stderr, leaving stdout strictly pure"
    );
    assert!(
        String::from_utf8_lossy(&out2.stderr).contains("differs from plugin manifest"),
        "expected log_info on stderr, got: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
}

#[test]
fn prune_old_versioned_bin_dirs_removes_old_versions_and_skips_current_and_non_version_dirs() {
    let tmp = TempDir::new().expect("tempdir");
    let bin_dir = tmp.path().join("bin");
    let old_dir = bin_dir.join("0.5.6");
    let cur_dir = bin_dir.join("0.5.7-dev.0");
    let foreign_dir = bin_dir.join("custom");
    fs::create_dir_all(&old_dir).expect("mkdir old_dir");
    fs::create_dir_all(&cur_dir).expect("mkdir cur_dir");
    fs::create_dir_all(&foreign_dir).expect("mkdir foreign_dir");
    fs::write(old_dir.join(STABLE_BIN_NAME), b"old").expect("write old");
    fs::write(cur_dir.join(STABLE_BIN_NAME), b"cur").expect("write cur");
    fs::write(foreign_dir.join("keep.txt"), b"keep").expect("write keep");

    assert!(is_versioned_bin_subdir_name("0.5.6"));
    assert!(is_versioned_bin_subdir_name("0.5.7-dev.0"));
    assert!(!is_versioned_bin_subdir_name("custom"));
    assert!(!is_versioned_bin_subdir_name(".version"));

    let mut warnings = Vec::new();
    prune_old_versioned_bin_dirs(&bin_dir, "0.5.7-dev.0", &mut warnings);
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert!(!old_dir.exists(), "old version dir must be pruned");
    assert!(
        cur_dir.join(STABLE_BIN_NAME).is_file(),
        "current version dir must be kept"
    );
    assert!(
        foreign_dir.join("keep.txt").is_file(),
        "non-version dir must be preserved"
    );
}

#[test]
fn agyc_binary_name_and_report_serde_preserve_backward_compatibility() {
    use companion_core::InstallChannel;

    use super::{AGYC_BINARY_NAME, InstallReport, UninstallReport};

    #[cfg(windows)]
    assert_eq!(AGYC_BINARY_NAME, "agyc.exe");
    #[cfg(not(windows))]
    assert_eq!(AGYC_BINARY_NAME, "agyc");

    let mut report = InstallReport {
        ok: true,
        version: "1.1.1-dev.2".to_string(),
        install_channel: InstallChannel::Local,
        binary_path: PathBuf::from("/tmp/bin/agy-companion"),
        local_bin_symlink: Some(PathBuf::from("/tmp/.local/bin/agy-companion")),
        agyc_launcher: None,
        plugin_dir: PathBuf::from("/tmp/plugins/agy-companion"),
        listen_port: 24141,
        port_auto_selected: false,
        launcher_integration: None,
        windows_shortcut: None,
        proxy_started: false,
        proxy_replaced: false,
        proxy_version: None,
        antigravity_running: false,
        uninstall_command: "agy-companion uninstall".to_string(),
        warnings: Vec::new(),
    };
    let without_agyc = serde_json::to_value(&report).expect("serialize without agyc_launcher");
    assert!(
        without_agyc.get("agyc_launcher").is_none(),
        "None agyc_launcher should be omitted from JSON"
    );
    let legacy_install: InstallReport =
        serde_json::from_value(without_agyc).expect("deserialize legacy InstallReport");
    assert_eq!(legacy_install.agyc_launcher, None);

    report.agyc_launcher = Some(PathBuf::from("/tmp/.local/bin/agyc"));
    let with_agyc = serde_json::to_value(&report).expect("serialize with agyc_launcher");
    assert_eq!(with_agyc["agyc_launcher"], "/tmp/.local/bin/agyc");

    let legacy_uninstall_json = serde_json::json!({
        "ok": true,
        "dry_run": false,
        "purge": false,
        "rc_modified": [],
        "rc_deleted": [],
        "rc_manual_remaining": [],
        "env_script_removed": false,
        "plugin_dir_removed": true,
        "proxy_stopped": false,
        "proxy_pid": null,
        "binary_removed": true,
        "local_bin_symlink_removed": true,
        "windows_shortcut_removed": false,
        "purged_paths": [],
        "preserved_paths": [],
        "warnings": []
    });
    let legacy_uninstall: UninstallReport =
        serde_json::from_value(legacy_uninstall_json).expect("deserialize legacy UninstallReport");
    assert!(!legacy_uninstall.agyc_launcher_removed);
}

#[cfg(unix)]
#[test]
fn unix_agyc_local_bin_symlink_install_preserves_foreign_entries_and_never_touches_shell_rcs() {
    use std::os::unix::fs::symlink;

    use super::AGYC_BINARY_NAME;
    use super::bundle::{
        install_local_bin_symlink, install_local_bin_symlink_named, symlink_points_to_path,
    };

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let bin_dir = tmp.path().join("data/bin");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&bin_dir).expect("mkdir bin_dir");
    let stable_bin = bin_dir.join(STABLE_BIN_NAME);
    fs::write(&stable_bin, b"companion-bin").expect("write stable_bin");

    // Pre-populate shell RC files and verify install_local_bin_symlink_named never modifies them.
    let rc_files = [
        (home.join(".bashrc"), "# user bashrc\n"),
        (home.join(".zshrc"), "# user zshrc\n"),
        (home.join(".zlogin"), "# user zlogin\n"),
        (home.join(".profile"), "# user profile\n"),
        (home.join(".config/fish/config.fish"), "# user fish\n"),
    ];
    for (rc_path, content) in &rc_files {
        if let Some(parent) = rc_path.parent() {
            fs::create_dir_all(parent).expect("mkdir rc parent");
        }
        fs::write(rc_path, content).expect("write rc sentinel");
    }

    let mut warnings = Vec::new();
    let companion_link =
        install_local_bin_symlink(&home, &stable_bin, &mut warnings).expect("companion symlink");
    let agyc_link =
        install_local_bin_symlink_named(&home, &stable_bin, AGYC_BINARY_NAME, &mut warnings)
            .expect("agyc symlink");
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert_eq!(companion_link, home.join(".local/bin/agy-companion"));
    assert_eq!(agyc_link, home.join(".local/bin/agyc"));
    assert!(symlink_points_to_path(&companion_link, &stable_bin));
    assert!(symlink_points_to_path(&agyc_link, &stable_bin));

    // Refreshing an owned agyc symlink succeeds with zero warnings.
    let refreshed =
        install_local_bin_symlink_named(&home, &stable_bin, AGYC_BINARY_NAME, &mut warnings)
            .expect("refresh owned agyc symlink");
    assert_eq!(refreshed, agyc_link);
    assert!(
        warnings.is_empty(),
        "unexpected warnings on refresh: {warnings:?}"
    );

    for (rc_path, content) in &rc_files {
        assert_eq!(
            fs::read_to_string(rc_path).expect("read rc sentinel"),
            *content,
            "shell RC '{}' must never be modified for agyc",
            rc_path.display()
        );
    }

    // Existing regular file at ~/.local/bin/agyc must NOT be overwritten.
    fs::remove_file(&agyc_link).expect("remove owned agyc symlink");
    fs::write(&agyc_link, b"foreign-regular-agyc").expect("write regular file");
    let mut reg_warnings = Vec::new();
    assert_eq!(
        install_local_bin_symlink_named(&home, &stable_bin, AGYC_BINARY_NAME, &mut reg_warnings),
        None
    );
    assert_eq!(
        fs::read(&agyc_link).expect("read regular file"),
        b"foreign-regular-agyc"
    );
    assert!(
        reg_warnings
            .iter()
            .any(|w| w.contains("leaving existing non-symlink")),
        "expected non-symlink warning, got: {reg_warnings:?}"
    );

    // Existing foreign symlink at ~/.local/bin/agyc must NOT be overwritten.
    fs::remove_file(&agyc_link).expect("remove regular file");
    let foreign_target = tmp.path().join("other-cli");
    fs::write(&foreign_target, b"other").expect("write foreign target");
    symlink(&foreign_target, &agyc_link).expect("create foreign symlink");
    let mut sym_warnings = Vec::new();
    assert_eq!(
        install_local_bin_symlink_named(&home, &stable_bin, AGYC_BINARY_NAME, &mut sym_warnings),
        None
    );
    assert_eq!(
        fs::read_link(&agyc_link).expect("read foreign symlink"),
        foreign_target
    );
    assert!(
        sym_warnings
            .iter()
            .any(|w| w.contains("leaving existing foreign symlink")),
        "expected foreign symlink warning, got: {sym_warnings:?}"
    );
}

#[cfg(unix)]
#[test]
fn unix_agyc_uninstall_verifies_ownership_before_deleting_stable_bin_and_preserves_foreign() {
    use std::os::unix::fs::symlink;

    use super::AGYC_BINARY_NAME;
    use super::bundle::{install_local_bin_symlink, install_local_bin_symlink_named};
    use super::uninstall::remove_owned_local_bin_symlinks;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let bin_dir = tmp.path().join("data/bin");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&bin_dir).expect("mkdir bin_dir");
    let stable_bin = bin_dir.join(STABLE_BIN_NAME);
    fs::write(&stable_bin, b"companion-bin").expect("write stable_bin");

    let mut warnings = Vec::new();
    let companion_link =
        install_local_bin_symlink(&home, &stable_bin, &mut warnings).expect("companion link");
    let agyc_link =
        install_local_bin_symlink_named(&home, &stable_bin, AGYC_BINARY_NAME, &mut warnings)
            .expect("agyc link");
    assert!(warnings.is_empty());

    // Dry run reports removal without deleting either symlink.
    let dry_res = remove_owned_local_bin_symlinks(&home, &stable_bin, true, &mut warnings)
        .expect("dry run remove symlinks");
    assert_eq!(dry_res, (true, true));
    assert!(fs::symlink_metadata(&companion_link).is_ok());
    assert!(fs::symlink_metadata(&agyc_link).is_ok());
    assert!(warnings.is_empty());

    // Real uninstall removes both owned symlinks while stable_bin is still on disk.
    let real_res = remove_owned_local_bin_symlinks(&home, &stable_bin, false, &mut warnings)
        .expect("real remove symlinks");
    assert_eq!(real_res, (true, true));
    assert!(fs::symlink_metadata(&companion_link).is_err());
    assert!(fs::symlink_metadata(&agyc_link).is_err());
    assert!(stable_bin.is_file());
    assert!(warnings.is_empty());

    // Foreign symlink at ~/.local/bin/agyc is preserved on both dry-run and real uninstall.
    let companion_link =
        install_local_bin_symlink(&home, &stable_bin, &mut warnings).expect("companion link 2");
    let foreign_target = tmp.path().join("foreign-agyc");
    fs::write(&foreign_target, b"foreign").expect("write foreign");
    symlink(&foreign_target, &agyc_link).expect("symlink foreign");

    let mut dry_foreign_warnings = Vec::new();
    let dry_foreign =
        remove_owned_local_bin_symlinks(&home, &stable_bin, true, &mut dry_foreign_warnings)
            .expect("dry foreign");
    assert_eq!(dry_foreign, (true, false));
    assert!(fs::symlink_metadata(&agyc_link).is_ok());
    assert!(
        dry_foreign_warnings
            .iter()
            .any(|w| w.contains("preserving foreign symlink")),
        "expected foreign warning on dry run: {dry_foreign_warnings:?}"
    );

    let mut real_foreign_warnings = Vec::new();
    let real_foreign =
        remove_owned_local_bin_symlinks(&home, &stable_bin, false, &mut real_foreign_warnings)
            .expect("real foreign");
    assert_eq!(real_foreign, (true, false));
    assert!(fs::symlink_metadata(&companion_link).is_err());
    assert_eq!(
        fs::read_link(&agyc_link).expect("foreign link preserved"),
        foreign_target
    );
    assert!(
        real_foreign_warnings
            .iter()
            .any(|w| w.contains("preserving foreign symlink")),
        "expected foreign warning on real run: {real_foreign_warnings:?}"
    );

    // Non-symlink regular file at ~/.local/bin/agyc is also preserved with warning.
    fs::remove_file(&agyc_link).expect("rm foreign symlink");
    fs::write(&agyc_link, b"regular-user-file").expect("write regular agyc");
    let mut file_warnings = Vec::new();
    let file_res = remove_owned_local_bin_symlinks(&home, &stable_bin, false, &mut file_warnings)
        .expect("regular file agyc");
    assert_eq!(file_res, (false, false));
    assert_eq!(
        fs::read(&agyc_link).expect("regular file preserved"),
        b"regular-user-file"
    );
    assert!(
        file_warnings
            .iter()
            .any(|w| w.contains("preserving non-symlink file")),
        "expected non-symlink warning: {file_warnings:?}"
    );
}

#[test]
fn windows_agyc_hardlink_helper_creates_updates_preserves_and_rejects_symlinks() {
    use super::uninstall::remove_windows_bin_with_locked_fallback;
    use super::windows::{WINDOWS_AGYC_BIN_NAME, install_windows_agyc_hardlink};

    let tmp = TempDir::new().expect("tempdir");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin_dir");
    let stable_bin = bin_dir.join(STABLE_BIN_NAME);
    fs::write(&stable_bin, b"companion-v1").expect("write stable_bin v1");

    // 1. Fresh install creates hardlinked agyc.exe in bin_dir.
    let mut warnings = Vec::new();
    let agyc_exe = install_windows_agyc_hardlink(&bin_dir, &stable_bin, false, &mut warnings)
        .expect("create agyc.exe hardlink");
    assert_eq!(agyc_exe, bin_dir.join(WINDOWS_AGYC_BIN_NAME));
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert_eq!(fs::read(&agyc_exe).expect("read agyc"), b"companion-v1");
    assert!(files_have_identical_bytes(&stable_bin, &agyc_exe));

    #[cfg(unix)]
    let initial_ino = {
        use std::os::unix::fs::MetadataExt;
        let stable_meta = fs::symlink_metadata(&stable_bin).expect("stable meta");
        let agyc_meta = fs::symlink_metadata(&agyc_exe).expect("agyc meta");
        assert_eq!(
            stable_meta.ino(),
            agyc_meta.ino(),
            "agyc.exe must share the same inode as stable_bin via hardlink"
        );
        agyc_meta.ino()
    };

    // 2. Re-running when already hardlinked preserves existing entry without rewriting.
    let preserved = install_windows_agyc_hardlink(&bin_dir, &stable_bin, true, &mut warnings)
        .expect("preserve existing hardlink");
    assert_eq!(preserved, agyc_exe);
    assert!(warnings.is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            fs::symlink_metadata(&agyc_exe).expect("meta").ino(),
            initial_ino
        );
    }

    // 3. When stable_bin is replaced with a new inode/bytes, agyc.exe is updated to the new link.
    let new_stable = bin_dir.join("new_stable_tmp");
    fs::write(&new_stable, b"companion-v2-longer").expect("write stable_bin v2");
    fs::rename(&new_stable, &stable_bin).expect("swap stable_bin");
    let updated = install_windows_agyc_hardlink(&bin_dir, &stable_bin, true, &mut warnings)
        .expect("update agyc.exe hardlink");
    assert_eq!(updated, agyc_exe);
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert_eq!(
        fs::read(&agyc_exe).expect("read updated agyc"),
        b"companion-v2-longer"
    );

    // 4. Uninstall helper respects dry_run and removes regular agyc.exe cleanly.
    let mut uninst_warnings = Vec::new();
    assert!(
        remove_windows_bin_with_locked_fallback(
            &bin_dir,
            &agyc_exe,
            "agyc",
            true,
            &mut uninst_warnings
        )
        .expect("dry run remove")
    );
    assert!(agyc_exe.is_file());
    assert!(
        remove_windows_bin_with_locked_fallback(
            &bin_dir,
            &agyc_exe,
            "agyc",
            false,
            &mut uninst_warnings
        )
        .expect("real remove")
    );
    assert!(!agyc_exe.exists());
    assert!(uninst_warnings.is_empty());

    // 5. Rejects symlinks and directories at agyc.exe fail-closed.
    fs::create_dir_all(&agyc_exe).expect("mkdir dir at agyc.exe");
    let mut dir_warnings = Vec::new();
    assert_eq!(
        install_windows_agyc_hardlink(&bin_dir, &stable_bin, false, &mut dir_warnings),
        None
    );
    assert!(
        dir_warnings
            .iter()
            .any(|w| w.contains("leaving existing non-regular")),
        "expected non-regular warning: {dir_warnings:?}"
    );
    assert!(
        !remove_windows_bin_with_locked_fallback(
            &bin_dir,
            &agyc_exe,
            "agyc",
            false,
            &mut dir_warnings
        )
        .expect("directory not removed")
    );
    fs::remove_dir(&agyc_exe).expect("rmdir agyc.exe");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&stable_bin, &agyc_exe).expect("symlink agyc.exe");
        let mut sym_warnings = Vec::new();
        assert_eq!(
            install_windows_agyc_hardlink(&bin_dir, &stable_bin, false, &mut sym_warnings),
            None
        );
        assert!(
            sym_warnings
                .iter()
                .any(|w| w.contains("leaving existing symlink")),
            "expected symlink warning: {sym_warnings:?}"
        );
        assert!(
            !remove_windows_bin_with_locked_fallback(
                &bin_dir,
                &agyc_exe,
                "agyc",
                false,
                &mut sym_warnings
            )
            .expect("symlink not removed")
        );
        assert!(
            fs::symlink_metadata(&agyc_exe)
                .expect("symlink intact")
                .file_type()
                .is_symlink()
        );
    }
}

#[cfg(windows)]
mod windows_plugin_tests {
    use std::fs::{self, File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::super::bundle::{PLUGIN_DIR_NAME, STABLE_BIN_NAME, is_companion_plugin_dir};
    use super::super::windows_plugin::{
        RenderedPluginFile, WindowsPluginUninstallStep3, apply_windows_plugin_install,
        apply_windows_plugin_install_with_backoffs,
        finalize_plugin_dir_cleanup_windows_with_backoffs, is_windows_lock_error,
        prepare_windows_plugin_install, prepare_windows_plugin_install_with_bundle,
        uninstall_plugin_dir_step3_windows,
    };

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    const FILE_SHARE_DELETE: u32 = 0x4;
    const FAST_BACKOFFS: [Duration; 2] = [Duration::from_millis(1), Duration::from_millis(2)];

    struct HandleLockGuard(Option<File>);
    impl Drop for HandleLockGuard {
        fn drop(&mut self) {
            drop(self.0.take());
        }
    }

    fn open_locked_dir_handle(path: &Path, share_mode: u32) -> HandleLockGuard {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .share_mode(share_mode)
            .open(path)
            .unwrap_or_else(|e| panic!("open_locked_dir_handle({}): {e}", path.display()));
        HandleLockGuard(Some(file))
    }

    fn open_locked_file_handle(path: &Path, share_mode: u32) -> HandleLockGuard {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(share_mode)
            .open(path)
            .unwrap_or_else(|e| panic!("open_locked_file_handle({}): {e}", path.display()));
        HandleLockGuard(Some(file))
    }

    fn create_ntfs_junction(link: &Path, target: &Path) {
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status()
            .expect("spawn cmd mklink /J");
        assert!(
            status.success(),
            "mklink /J {} -> {} failed",
            link.display(),
            target.display()
        );
    }

    fn synthetic_bundle(
        version: &str,
        readme_body: &str,
        lowercase_case: bool,
    ) -> Vec<RenderedPluginFile> {
        let readme_path = if lowercase_case {
            "readme.md"
        } else {
            "README.md"
        };
        let logo_path = if lowercase_case {
            "Assets/logo.svg"
        } else {
            "assets/logo.svg"
        };
        vec![
            RenderedPluginFile {
                rel_path: readme_path.to_string(),
                bytes: readme_body.as_bytes().to_vec(),
            },
            RenderedPluginFile {
                rel_path: logo_path.to_string(),
                bytes: b"<svg>logo-v1</svg>".to_vec(),
            },
            RenderedPluginFile {
                rel_path: "sidecars/proxy/sidecar.json".to_string(),
                bytes: format!(r#"{{"command":"agy.exe","version":"{version}"}}"#).into_bytes(),
            },
            RenderedPluginFile {
                rel_path: "skills/companion/SKILL.md".to_string(),
                bytes: format!("# Skill {version}\n").into_bytes(),
            },
            RenderedPluginFile {
                rel_path: "scripts/run-companion.sh".to_string(),
                bytes: b"#!/bin/sh\n".to_vec(),
            },
            RenderedPluginFile {
                rel_path: "plugin.json".to_string(),
                bytes: format!(r#"{{"name":"agy-companion","version":"{version}"}}"#).into_bytes(),
            },
        ]
    }

    fn assert_no_temp_leftovers(dir: &Path) {
        for entry in fs::read_dir(dir).expect("read_dir") {
            let name = entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
            assert!(
                !name.contains(".stage.") && !name.contains(".backup.") && !name.contains(".tmp."),
                "unexpected leftover temp entry '{name}' in {}",
                dir.display()
            );
        }
    }

    #[test]
    fn live_upgrade_succeeds_under_descendant_and_dir_cwd_locks_with_case_normalization() {
        let tmp = TempDir::new().expect("tempdir");

        // (a) Descendant lock (os error 5) + stale file & stale subdir pruning.
        {
            let config_root = tmp.path().join("case_a_config");
            let plugins_root = config_root.join("plugins");
            fs::create_dir_all(&plugins_root).expect("mkdir plugins_root");
            let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);

            let v1 = synthetic_bundle("0.1.0", "v1 readme\n", false);
            let prep1 =
                prepare_windows_plugin_install_with_bundle(&plugins_root, v1).expect("prep1");
            let mut w1 = Vec::new();
            apply_windows_plugin_install_with_backoffs(
                prep1,
                &plugins_root,
                &plugin_target,
                &mut w1,
                &FAST_BACKOFFS,
            )
            .expect("install v1");
            assert!(w1.is_empty());

            fs::write(plugin_target.join("stale_marker.txt"), "stale").expect("write stale");
            let stale_sub = plugin_target.join("skills").join("stale_dir");
            fs::create_dir_all(&stale_sub).expect("mkdir stale_sub");
            fs::write(stale_sub.join("old.txt"), "old").expect("write old");

            let _desc_lock = open_locked_dir_handle(
                &plugin_target.join("sidecars").join("proxy"),
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            );
            let probe_backup = config_root.join(".probe_backup_a");
            let rename_err = fs::rename(&plugin_target, &probe_backup)
                .expect_err("descendant handle must block directory rename");
            assert_eq!(
                rename_err.raw_os_error(),
                Some(5),
                "expected ERROR_ACCESS_DENIED (5), got: {rename_err:?}"
            );

            let v2 = synthetic_bundle("0.2.0", "v2 readme\n", false);
            let prep2 = prepare_windows_plugin_install_with_bundle(&plugins_root, v2.clone())
                .expect("prep2");
            let mut w2 = Vec::new();
            apply_windows_plugin_install_with_backoffs(
                prep2,
                &plugins_root,
                &plugin_target,
                &mut w2,
                &FAST_BACKOFFS,
            )
            .expect("upgrade under descendant lock");
            assert!(
                w2.iter()
                    .any(|w| w.contains("updated plugin files in place")),
                "expected in-place fallback warning, got: {w2:?}"
            );
            assert!(!plugin_target.join("stale_marker.txt").exists());
            assert!(!stale_sub.exists());
            for expected in &v2 {
                assert_eq!(
                    fs::read(plugin_target.join(&expected.rel_path)).expect("read v2 file"),
                    expected.bytes
                );
            }
            assert_no_temp_leftovers(&plugins_root);
            assert_no_temp_leftovers(&config_root);
        }

        // (b) Dir cwd lock (os error 32) + NTFS case-insensitive matching.
        {
            let config_root = tmp.path().join("case_b_config");
            let plugins_root = config_root.join("plugins");
            fs::create_dir_all(&plugins_root).expect("mkdir plugins_root");
            let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);

            let v1_mixed = synthetic_bundle("0.1.0", "v1 mixed\n", true);
            let prep1 =
                prepare_windows_plugin_install_with_bundle(&plugins_root, v1_mixed).expect("prep1");
            let mut w1 = Vec::new();
            apply_windows_plugin_install(prep1, &plugins_root, &plugin_target, &mut w1)
                .expect("install v1 mixed");

            let _dir_lock =
                open_locked_dir_handle(&plugin_target, FILE_SHARE_READ | FILE_SHARE_WRITE);
            let probe_backup = config_root.join(".probe_backup_b");
            let rename_err = fs::rename(&plugin_target, &probe_backup)
                .expect_err("dir cwd handle must block directory rename");
            assert_eq!(
                rename_err.raw_os_error(),
                Some(32),
                "expected ERROR_SHARING_VIOLATION (32), got: {rename_err:?}"
            );

            let v2_canon = synthetic_bundle("0.2.0", "v2 canonical\n", false);
            let prep2 = prepare_windows_plugin_install_with_bundle(&plugins_root, v2_canon.clone())
                .expect("prep2");
            let mut w2 = Vec::new();
            apply_windows_plugin_install(prep2, &plugins_root, &plugin_target, &mut w2)
                .expect("upgrade under dir cwd lock");
            assert!(
                w2.iter()
                    .any(|w| w.contains("updated plugin files in place")),
                "expected in-place fallback warning, got: {w2:?}"
            );
            for expected in &v2_canon {
                assert_eq!(
                    fs::read(plugin_target.join(&expected.rel_path)).expect("read v2 file"),
                    expected.bytes
                );
            }
            assert_no_temp_leftovers(&plugins_root);
            assert_no_temp_leftovers(&config_root);
        }
    }

    #[test]
    fn in_place_skips_locked_unchanged_warns_on_locked_stale_subdir_and_rolls_back_on_locked_stale_file()
     {
        let tmp = TempDir::new().expect("tempdir");

        // Sub-case A: locked unchanged logo.svg skipped + locked nested stale subdir warns & succeeds (os error 145 cascade).
        {
            let config_root = tmp.path().join("lenient_config");
            let plugins_root = config_root.join("plugins");
            fs::create_dir_all(&plugins_root).expect("mkdir plugins_root");
            let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);

            let v1 = synthetic_bundle("0.1.0", "v1\n", false);
            let prep1 =
                prepare_windows_plugin_install_with_bundle(&plugins_root, v1).expect("prep1");
            let mut w1 = Vec::new();
            apply_windows_plugin_install_with_backoffs(
                prep1,
                &plugins_root,
                &plugin_target,
                &mut w1,
                &FAST_BACKOFFS,
            )
            .expect("install v1");

            let old_outer = plugin_target.join("skills").join("old_outer");
            let old_inner = old_outer.join("old_inner");
            fs::create_dir_all(&old_inner).expect("mkdir old_inner");
            let old_file = old_inner.join("old.txt");
            fs::write(&old_file, "stale").expect("write old.txt");

            let _root_lock =
                open_locked_dir_handle(&plugin_target, FILE_SHARE_READ | FILE_SHARE_WRITE);
            let _logo_lock = open_locked_file_handle(
                &plugin_target.join("assets").join("logo.svg"),
                FILE_SHARE_READ,
            );
            let _inner_dir_lock =
                open_locked_dir_handle(&old_inner, FILE_SHARE_READ | FILE_SHARE_WRITE);

            let v2 = synthetic_bundle("0.2.0", "v2\n", false);
            let prep2 = prepare_windows_plugin_install_with_bundle(&plugins_root, v2.clone())
                .expect("prep2");
            let mut w2 = Vec::new();
            apply_windows_plugin_install_with_backoffs(
                prep2,
                &plugins_root,
                &plugin_target,
                &mut w2,
                &FAST_BACKOFFS,
            )
            .expect(
                "upgrade must succeed with locked unchanged file and locked empty stale subdir",
            );

            assert!(
                !old_file.exists(),
                "stale file inside locked dir must be deleted"
            );
            assert!(old_inner.is_dir(), "locked empty subdir retained");
            assert!(
                old_outer.is_dir(),
                "ancestor of locked empty subdir retained"
            );
            assert!(
                w2.iter().any(|w| w.contains("stale plugin subdirectory")),
                "expected stale subdir warning, got: {w2:?}"
            );
            assert!(
                w2.iter()
                    .any(|w| w.contains("updated plugin files in place")),
                "expected in-place warning, got: {w2:?}"
            );
            assert_eq!(
                fs::read(plugin_target.join("plugin.json")).expect("read v2 plugin.json"),
                v2.last().expect("plugin.json").bytes
            );
        }

        // Sub-case B: locked stale file fails and rolls back v2 edits to v1.
        {
            let config_root = tmp.path().join("stale_file_rb_config");
            let plugins_root = config_root.join("plugins");
            fs::create_dir_all(&plugins_root).expect("mkdir plugins_root");
            let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);

            let v1 = synthetic_bundle("0.1.0", "v1 keep\n", false);
            let prep1 = prepare_windows_plugin_install_with_bundle(&plugins_root, v1.clone())
                .expect("prep1");
            let mut w1 = Vec::new();
            apply_windows_plugin_install_with_backoffs(
                prep1,
                &plugins_root,
                &plugin_target,
                &mut w1,
                &FAST_BACKOFFS,
            )
            .expect("install v1");

            let stale_locked = plugin_target.join("stale_locked.txt");
            fs::write(&stale_locked, "locked").expect("write stale_locked");

            let _dir_lock =
                open_locked_dir_handle(&plugin_target, FILE_SHARE_READ | FILE_SHARE_WRITE);
            let _file_lock = open_locked_file_handle(&stale_locked, FILE_SHARE_READ);
            let rm_err = fs::remove_file(&stale_locked)
                .expect_err("FILE_SHARE_READ without DELETE must block remove_file");
            assert!(
                is_windows_lock_error(&rm_err),
                "expected lock err, got: {rm_err:?}"
            );

            let v2 = synthetic_bundle("0.2.0", "v2 must rollback\n", false);
            let prep2 =
                prepare_windows_plugin_install_with_bundle(&plugins_root, v2).expect("prep2");
            let mut w2 = Vec::new();
            let err = apply_windows_plugin_install_with_backoffs(
                prep2,
                &plugins_root,
                &plugin_target,
                &mut w2,
                &FAST_BACKOFFS,
            )
            .expect_err("locked stale file must fail and roll back");

            assert!(
                err.to_string().contains("Quit Antigravity"),
                "expected quit guidance: {err}"
            );
            assert!(
                w2.is_empty(),
                "warnings must not be polluted on rollback, got: {w2:?}"
            );
            assert_eq!(
                fs::read_to_string(plugin_target.join("README.md")).expect("readme rolled back"),
                "v1 keep\n"
            );
            assert_eq!(
                fs::read(plugin_target.join("plugin.json")).expect("plugin.json rolled back"),
                v1.last().expect("plugin.json").bytes
            );
        }
    }

    #[test]
    fn locked_plugin_json_fails_with_guidance_and_rolls_back_all_modified_files() {
        let tmp = TempDir::new().expect("tempdir");
        let config_root = tmp.path().join("cfg");
        let plugins_root = config_root.join("plugins");
        fs::create_dir_all(&plugins_root).expect("mkdir plugins_root");
        let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);

        let v1 = synthetic_bundle("0.1.0", "v1 readme\n", false);
        let prep1 =
            prepare_windows_plugin_install_with_bundle(&plugins_root, v1.clone()).expect("prep1");
        let mut w1 = Vec::new();
        apply_windows_plugin_install_with_backoffs(
            prep1,
            &plugins_root,
            &plugin_target,
            &mut w1,
            &FAST_BACKOFFS,
        )
        .expect("install v1");

        let manifest_path = plugin_target.join("plugin.json");
        let _dir_lock = open_locked_dir_handle(&plugin_target, FILE_SHARE_READ | FILE_SHARE_WRITE);
        let _manifest_lock = open_locked_file_handle(&manifest_path, FILE_SHARE_READ);

        let probe_tmp = config_root.join("probe_manifest.tmp");
        fs::write(&probe_tmp, b"probe").expect("write probe");
        let ren_err = fs::rename(&probe_tmp, &manifest_path)
            .expect_err("FILE_SHARE_READ without DELETE must block rename onto plugin.json");
        assert!(
            is_windows_lock_error(&ren_err),
            "expected lock err, got: {ren_err:?}"
        );
        let _ = fs::remove_file(&probe_tmp);

        let v2 = synthetic_bundle("0.2.0", "v2 readme\n", false);
        let prep2 = prepare_windows_plugin_install_with_bundle(&plugins_root, v2).expect("prep2");
        let mut w2 = Vec::new();
        // Exercise production-default backoffs in this rollback test (~400ms).
        let err = apply_windows_plugin_install(prep2, &plugins_root, &plugin_target, &mut w2)
            .expect_err("locked plugin.json must fail");

        assert!(
            err.to_string().contains("Quit Antigravity"),
            "expected Quit Antigravity guidance: {err}"
        );
        assert!(
            w2.is_empty(),
            "warnings must not contain spurious in-place message on rollback: {w2:?}"
        );
        assert_eq!(
            fs::read_to_string(plugin_target.join("README.md")).expect("readme rolled back"),
            "v1 readme\n"
        );
        assert_eq!(
            fs::read(plugin_target.join("sidecars/proxy/sidecar.json"))
                .expect("sidecar rolled back"),
            v1[2].bytes
        );
        assert_eq!(
            fs::read(&manifest_path).expect("plugin.json rolled back"),
            v1[5].bytes
        );
    }

    #[test]
    fn fresh_install_under_plugins_root_lock_sibling_edge_cases_and_junction_rejection() {
        let tmp = TempDir::new().expect("tempdir");

        // 1. Fresh install succeeds while plugins_root itself is locked via sibling staging.
        {
            let config_root = tmp.path().join("fresh_cfg");
            let plugins_root = config_root.join("plugins");
            fs::create_dir_all(&plugins_root).expect("mkdir plugins_root");
            let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);
            let stable_bin = tmp.path().join("bin").join(STABLE_BIN_NAME);
            let versioned_bin = tmp
                .path()
                .join("bin")
                .join(env!("CARGO_PKG_VERSION"))
                .join(STABLE_BIN_NAME);

            let _plugins_root_lock =
                open_locked_dir_handle(&plugins_root, FILE_SHARE_READ | FILE_SHARE_WRITE);
            let prepared =
                prepare_windows_plugin_install(&plugins_root, &stable_bin, &versioned_bin)
                    .expect("prepare fresh");
            assert!(prepared.staged.is_some(), "should stage in sibling parent");
            let mut warnings = Vec::new();
            apply_windows_plugin_install(prepared, &plugins_root, &plugin_target, &mut warnings)
                .expect("fresh install under plugins_root lock");
            assert!(warnings.is_empty());
            assert!(is_companion_plugin_dir(&plugin_target).expect("valid plugin"));
            assert_no_temp_leftovers(&plugins_root);
            assert_no_temp_leftovers(&config_root);
        }

        // 2. Junctioned parent falls back to direct-create without traversing the junction,
        //    and locked target directory returns actionable Quit Antigravity error.
        {
            let outside_parent = tmp.path().join("outside_parent");
            fs::create_dir_all(&outside_parent).expect("mkdir outside_parent");
            let junction_parent = tmp.path().join("junction_parent");
            create_ntfs_junction(&junction_parent, &outside_parent);

            let plugins_root = junction_parent.join("plugins");
            fs::create_dir_all(&plugins_root).expect("mkdir plugins");
            let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);

            let v1 = synthetic_bundle("0.1.0", "direct create\n", false);
            let prepared =
                prepare_windows_plugin_install_with_bundle(&plugins_root, v1).expect("prepare");
            assert!(
                prepared.sibling_root.is_none() && prepared.staged.is_none(),
                "junctioned parent must not be used for sibling staging"
            );
            let mut warnings = Vec::new();
            apply_windows_plugin_install_with_backoffs(
                prepared,
                &plugins_root,
                &plugin_target,
                &mut warnings,
                &FAST_BACKOFFS,
            )
            .expect("direct-create fallback should succeed");
            assert!(plugin_target.join("plugin.json").is_file());
            assert_no_temp_leftovers(&outside_parent);

            // 2b. Missing parent yields None sibling staging, and a locked target returns actionable Quit Antigravity error.
            let missing_parent_plugins = tmp.path().join("missing_parent").join("plugins");
            let prep_missing_parent = prepare_windows_plugin_install_with_bundle(
                &missing_parent_plugins,
                synthetic_bundle("0.1.0", "missing parent\n", false),
            )
            .expect("prepare with missing parent");
            assert!(
                prep_missing_parent.sibling_root.is_none() && prep_missing_parent.staged.is_none(),
                "missing parent must not yield sibling staging"
            );

            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            let locked_plugins_root = tmp.path().join("locked_target_cfg").join("plugins");
            fs::create_dir_all(&locked_plugins_root).expect("mkdir locked_plugins_root");
            let locked_target = locked_plugins_root.join(PLUGIN_DIR_NAME);
            let junc_real = tmp.path().join("locked_junc_real");
            fs::create_dir_all(&junc_real).expect("mkdir junc_real");
            create_ntfs_junction(&locked_target, &junc_real);
            let _locked_junc_guard = HandleLockGuard(Some(
                OpenOptions::new()
                    .read(true)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .open(&locked_target)
                    .expect("lock junction handle without FILE_SHARE_DELETE"),
            ));
            let prep_locked = prepare_windows_plugin_install_with_bundle(
                &locked_plugins_root,
                synthetic_bundle("0.1.0", "locked target\n", false),
            )
            .expect("prepare");
            let mut locked_warnings = Vec::new();
            let err = apply_windows_plugin_install_with_backoffs(
                prep_locked,
                &locked_plugins_root,
                &locked_target,
                &mut locked_warnings,
                &FAST_BACKOFFS,
            )
            .expect_err("locked target must fail with Quit Antigravity guidance");
            assert!(
                err.to_string().contains("Quit Antigravity"),
                "expected Quit Antigravity guidance, got: {err}"
            );
        }

        // 3. NTFS junction inside plugin_target is rejected fail-closed before any mutation.
        {
            let config_root = tmp.path().join("junc_inside_cfg");
            let plugins_root = config_root.join("plugins");
            fs::create_dir_all(&plugins_root).expect("mkdir plugins_root");
            let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);
            fs::create_dir_all(&plugin_target).expect("mkdir plugin_target");
            fs::write(plugin_target.join("README.md"), "UNTOUCHED\n").expect("write readme");
            fs::write(
                plugin_target.join("plugin.json"),
                r#"{"name":"agy-companion","version":"0.1.0"}"#,
            )
            .expect("write plugin.json");

            let outside_dir = tmp.path().join("outside_victim");
            fs::create_dir_all(&outside_dir).expect("mkdir outside_dir");
            fs::write(outside_dir.join("secret.txt"), "DO_NOT_TOUCH\n").expect("write secret");
            create_ntfs_junction(&plugin_target.join("skills"), &outside_dir);

            let _dir_lock =
                open_locked_dir_handle(&plugin_target, FILE_SHARE_READ | FILE_SHARE_WRITE);
            let v2 = synthetic_bundle("0.2.0", "SHOULD NOT WRITE\n", false);
            let prepared =
                prepare_windows_plugin_install_with_bundle(&plugins_root, v2).expect("prepare");
            let mut warnings = Vec::new();
            let err = apply_windows_plugin_install_with_backoffs(
                prepared,
                &plugins_root,
                &plugin_target,
                &mut warnings,
                &FAST_BACKOFFS,
            )
            .expect_err("junction inside plugin_target must be rejected fail-closed");
            assert!(
                err.to_string().to_lowercase().contains("symbolic link"),
                "expected symlink/junction rejection error, got: {err}"
            );
            assert_eq!(
                fs::read_to_string(plugin_target.join("README.md")).expect("readme untouched"),
                "UNTOUCHED\n"
            );
            assert_eq!(
                fs::read_to_string(outside_dir.join("secret.txt")).expect("outside untouched"),
                "DO_NOT_TOUCH\n"
            );
        }
    }

    #[test]
    fn windows_uninstall_handles_locked_root_and_descendant_cascade_then_cleans_up() {
        let tmp = TempDir::new().expect("tempdir");
        let plugins_root = tmp.path().join("plugins");
        fs::create_dir_all(&plugins_root).expect("mkdir plugins");
        let plugin_target = plugins_root.join(PLUGIN_DIR_NAME);
        let stable_bin = tmp.path().join("bin").join(STABLE_BIN_NAME);
        let versioned_bin = tmp
            .path()
            .join("bin")
            .join(env!("CARGO_PKG_VERSION"))
            .join(STABLE_BIN_NAME);

        let prepared = prepare_windows_plugin_install(&plugins_root, &stable_bin, &versioned_bin)
            .expect("prepare");
        let mut install_warnings = Vec::new();
        apply_windows_plugin_install(
            prepared,
            &plugins_root,
            &plugin_target,
            &mut install_warnings,
        )
        .expect("install plugin");

        let proxy_dir = plugin_target.join("sidecars").join("proxy");
        let manifest_path = plugin_target.join("plugin.json");
        let mcp_config_path = plugin_target.join("mcp_config.json");
        let sidecar_path = proxy_dir.join("sidecar.json");

        {
            let _root_lock =
                open_locked_dir_handle(&plugin_target, FILE_SHARE_READ | FILE_SHARE_WRITE);
            let _desc_lock = open_locked_dir_handle(
                &proxy_dir,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            );

            let step3 = uninstall_plugin_dir_step3_windows(&plugin_target)
                .expect("step3 must return PendingLockedDir without error");
            assert_eq!(step3, WindowsPluginUninstallStep3::PendingLockedDir);
            assert!(
                !manifest_path.exists(),
                "plugin.json must be removed in Step 3"
            );
            assert!(
                !mcp_config_path.exists(),
                "mcp_config.json must be removed in Step 3"
            );
            assert!(
                !sidecar_path.exists(),
                "sidecar.json must be removed in Step 3"
            );

            let mut warnings = Vec::new();
            let removed_while_locked = finalize_plugin_dir_cleanup_windows_with_backoffs(
                &plugin_target,
                &mut warnings,
                &FAST_BACKOFFS,
            )
            .expect("finalize while locked");
            assert!(!removed_while_locked);
            assert!(
                warnings.iter().any(
                    |w| w.contains("quit Antigravity completely to remove the empty directory")
                ),
                "expected empty directory warning, got: {warnings:?}"
            );
        }

        let mut final_warnings = Vec::new();
        let removed_after_drop = finalize_plugin_dir_cleanup_windows_with_backoffs(
            &plugin_target,
            &mut final_warnings,
            &FAST_BACKOFFS,
        )
        .expect("finalize after lock drop");
        assert!(removed_after_drop);
        assert!(final_warnings.is_empty());
        assert!(!plugin_target.exists());
    }

    #[test]
    fn inspect_gemini_subpath_chain_supports_ntfs_junction_root_and_rejects_unsafe_cases() {
        use super::super::safety::{
            ExistingDirSafety, ensure_non_symlink_dir, inspect_gemini_subpath_chain,
        };

        let tmp = TempDir::new().expect("tempdir");

        // 1. Junctioned ~/.gemini -> real dir: missing subdirs -> NotFound,
        //    ensure_non_symlink_dir creates config\plugins, then -> SafeDir.
        let target_dir = tmp.path().join("relocated_gemini");
        fs::create_dir_all(&target_dir).expect("mkdir target_dir");
        let junc_home = tmp.path().join("junc_home");
        fs::create_dir_all(&junc_home).expect("mkdir junc_home");
        create_ntfs_junction(&junc_home.join(".gemini"), &target_dir);

        let mut warnings = Vec::new();
        assert_eq!(
            inspect_gemini_subpath_chain(
                &junc_home,
                &["config", "plugins"],
                "plugins root",
                &mut warnings
            )
            .expect("junction missing subdirs"),
            ExistingDirSafety::NotFound
        );
        assert!(warnings.is_empty());

        let plugins_root = junc_home.join(".gemini").join("config").join("plugins");
        ensure_non_symlink_dir(&plugins_root, 0o755)
            .expect("ensure_non_symlink_dir creates config\\plugins across junction");
        assert!(target_dir.join("config").join("plugins").is_dir());
        assert_eq!(
            inspect_gemini_subpath_chain(
                &junc_home,
                &["config", "plugins"],
                "plugins root",
                &mut warnings
            )
            .expect("junction safe subdirs"),
            ExistingDirSafety::SafeDir
        );
        assert!(warnings.is_empty());

        // 2. Junctioned leaf (`plugins`) and intermediate (`config`) beneath junctioned ~/.gemini -> Unsafe.
        let victim = tmp.path().join("victim");
        fs::create_dir_all(&victim).expect("mkdir victim");
        fs::remove_dir_all(target_dir.join("config").join("plugins")).expect("rm plugins");
        create_ntfs_junction(&target_dir.join("config").join("plugins"), &victim);
        assert_eq!(
            inspect_gemini_subpath_chain(
                &junc_home,
                &["config", "plugins"],
                "plugins root",
                &mut warnings
            )
            .expect("junction leaf plugins"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(warnings.len(), 1);

        fs::remove_dir(target_dir.join("config").join("plugins")).expect("rm plugins junction");
        fs::remove_dir_all(target_dir.join("config")).expect("rm config");
        create_ntfs_junction(&target_dir.join("config"), &victim);
        warnings.clear();
        assert_eq!(
            inspect_gemini_subpath_chain(
                &junc_home,
                &["config", "plugins"],
                "plugins root",
                &mut warnings
            )
            .expect("junction intermediate config"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(warnings.len(), 1);

        // 3. Dangling junction ~/.gemini (target deleted after creation) -> Unsafe.
        let dangling_target = tmp.path().join("dangling_target");
        fs::create_dir_all(&dangling_target).expect("mkdir dangling_target");
        let dangling_home = tmp.path().join("dangling_home");
        fs::create_dir_all(&dangling_home).expect("mkdir dangling_home");
        create_ntfs_junction(&dangling_home.join(".gemini"), &dangling_target);
        fs::remove_dir(&dangling_target).expect("rm dangling_target");
        warnings.clear();
        assert_eq!(
            inspect_gemini_subpath_chain(
                &dangling_home,
                &["config", "plugins"],
                "plugins root",
                &mut warnings
            )
            .expect("dangling junction gemini"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(warnings.len(), 1);

        // 4. Junction loop ~/.gemini -> ~/.gemini -> Unsafe (ERROR_CANT_RESOLVE_FILENAME = 1921).
        let loop_home = tmp.path().join("loop_home");
        fs::create_dir_all(&loop_home).expect("mkdir loop_home");
        let loop_link = loop_home.join(".gemini");
        create_ntfs_junction(&loop_link, &loop_link);
        warnings.clear();
        assert_eq!(
            inspect_gemini_subpath_chain(
                &loop_home,
                &["config", "plugins"],
                "plugins root",
                &mut warnings
            )
            .expect("junction loop gemini"),
            ExistingDirSafety::Unsafe
        );
        assert_eq!(warnings.len(), 1);
    }
}
