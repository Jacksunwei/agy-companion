use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::thread;

use tempfile::TempDir;

use super::*;
use crate::fs_safe::FsError;

fn sample_entry(id: &str, cwd: &Path, updated_at_ms: u64) -> AgentSessionEntry {
    AgentSessionEntry {
        external_session_id: id.to_string(),
        cwd: cwd.to_path_buf(),
        updated_at_ms,
        last_model: Some("gpt-5.4".to_string()),
        last_mode: AgentMode::Plan,
    }
}

#[test]
fn day_0_missing_store_returns_empty_without_creating_files_and_validates_paths() {
    assert!(AgentSessionStore::new(PathBuf::from("../escape")).is_err());
    assert!(AgentSessionStore::new(PathBuf::from("")).is_err());
    assert!(agent_sessions_path(Path::new("../escape")).is_err());
    assert!(agent_sessions_lock_path(Path::new("bad\0dir")).is_err());

    let tmp = TempDir::new().unwrap();
    let runtime_dir = tmp.path().join("runtime-data");
    let store = AgentSessionStore::new(runtime_dir.clone()).unwrap();

    assert_eq!(store.load_all().unwrap(), AgentSessionsIndex::default());
    assert_eq!(
        store
            .get(AgentProviderId::Codex, "/Users/dev/repo")
            .unwrap(),
        None
    );
    assert!(
        !store
            .remove(AgentProviderId::Codex, "/Users/dev/repo")
            .unwrap()
    );
    assert!(
        !runtime_dir.exists(),
        "read/remove on missing Day-0 dir must not create runtime_data_dir"
    );
}

#[test]
fn roundtrip_0600_permissions_c1_zero_prompt_fields_and_eviction_bound() {
    let tmp = TempDir::new().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let store = AgentSessionStore::new(runtime_dir.clone()).unwrap();

    let repo_a = tmp.path().join("repo-a");
    let entry_a = AgentSessionEntry {
        external_session_id: "thread_019a_codex".to_string(),
        cwd: repo_a.clone(),
        updated_at_ms: 1_700_000_000_123,
        last_model: Some("gpt-5.4".to_string()),
        last_mode: AgentMode::Agent,
    };
    let key_a = repo_a.to_string_lossy().to_string();
    store
        .upsert(AgentProviderId::Codex, &key_a, entry_a.clone())
        .unwrap();

    let entry_b = AgentSessionEntry {
        external_session_id: "claude-uuid-4567".to_string(),
        cwd: repo_a.clone(),
        updated_at_ms: 1_700_000_000_456,
        last_model: None,
        last_mode: AgentMode::Plan,
    };
    store
        .upsert(AgentProviderId::Claude, &key_a, entry_b.clone())
        .unwrap();

    assert_eq!(
        store.get(AgentProviderId::Codex, &key_a).unwrap(),
        Some(entry_a.clone())
    );
    assert_eq!(
        store.get(AgentProviderId::Claude, &key_a).unwrap(),
        Some(entry_b)
    );

    // Charter C1: verify JSON structure contains ONLY allowlisted binding fields (no prompt/title/etc.)
    let raw_json = fs::read_to_string(store.path()).unwrap();
    let parsed_val: serde_json::Value = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(parsed_val["schema_version"], 1);
    let codex_obj = parsed_val["sessions"]["codex"][&key_a]
        .as_object()
        .expect("codex entry object");
    let mut keys: Vec<&str> = codex_obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "cwd",
            "external_session_id",
            "last_mode",
            "last_model",
            "updated_at_ms"
        ]
    );
    for forbidden in [
        "prompt",
        "response",
        "reply",
        "title",
        "summary",
        "transcript",
    ] {
        assert!(
            !raw_json.contains(forbidden),
            "unexpected C1 key '{forbidden}'"
        );
    }

    // Reject unknown fields (such as prompt/title) on load
    let poisoned = format!(
        r#"{{"schema_version":1,"sessions":{{"codex":{{"{key_a}":{{"external_session_id":"abc","cwd":"{}","updated_at_ms":1,"last_mode":"plan","prompt":"leak"}}}}}}}}"#,
        repo_a.display()
    );
    assert!(matches!(
        AgentSessionsIndex::from_json_str(&poisoned, &store.path()),
        Err(CoreError::ParseConfig { .. })
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir_mode = fs::metadata(&runtime_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
        let lock_mode = fs::metadata(store.lock_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        assert_eq!(lock_mode, 0o600);
    }

    // Remove and verify clean cleanup
    assert!(store.remove(AgentProviderId::Codex, &key_a).unwrap());
    assert!(!store.remove(AgentProviderId::Codex, &key_a).unwrap());
    assert_eq!(store.get(AgentProviderId::Codex, &key_a).unwrap(), None);

    // Bounded capacity evicts oldest entry
    let mut index = AgentSessionsIndex::default();
    for i in 0..=MAX_AGENT_SESSIONS_ENTRIES {
        let key = format!("/tmp/repo-{i}");
        let entry = sample_entry(&format!("sess_{i}"), Path::new(&key), i as u64 + 10);
        index
            .upsert(AgentProviderId::GrokBuild, key, entry)
            .unwrap();
    }
    assert_eq!(index.len(), MAX_AGENT_SESSIONS_ENTRIES);
    assert_eq!(index.get(AgentProviderId::GrokBuild, "/tmp/repo-0"), None);
    assert!(
        index
            .get(
                AgentProviderId::GrokBuild,
                &format!("/tmp/repo-{MAX_AGENT_SESSIONS_ENTRIES}")
            )
            .is_some()
    );
}

#[test]
fn rejects_traversal_flag_injection_symlinks_and_non_regular_files() {
    let tmp = TempDir::new().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let store = AgentSessionStore::new(runtime_dir.clone()).unwrap();

    // Validation rejects traversal, control chars, and CLI-flag external_session_id
    assert!(matches!(
        store.upsert(
            AgentProviderId::Codex,
            "../escape",
            sample_entry("sess_1", Path::new("/tmp/repo"), 1)
        ),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));
    assert!(matches!(
        store.upsert(
            AgentProviderId::Codex,
            "/tmp/repo",
            sample_entry("--dangerously-bypass", Path::new("/tmp/repo"), 1)
        ),
        Err(CoreError::InvalidField { .. })
    ));
    assert!(matches!(
        store.upsert(
            AgentProviderId::Codex,
            "/tmp/repo",
            sample_entry("sess_1", Path::new("/tmp/../escape"), 1)
        ),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));

    // Oversized file rejected
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::write(
        store.path(),
        vec![b' '; (MAX_AGENT_SESSIONS_FILE_BYTES + 1) as usize],
    )
    .unwrap();
    assert!(matches!(
        store.load_all(),
        Err(CoreError::Fs(FsError::SizeLimitExceeded { .. }))
    ));
    fs::remove_file(store.path()).unwrap();

    // Directory at agent-sessions.json rejected on load & upsert
    fs::create_dir(store.path()).unwrap();
    assert!(matches!(
        store.load_all(),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    assert!(matches!(
        store.upsert(
            AgentProviderId::Claude,
            "/tmp/repo",
            sample_entry("sess_1", Path::new("/tmp/repo"), 1)
        ),
        Err(CoreError::Fs(FsError::NotRegularFile { .. }))
    ));
    fs::remove_dir(store.path()).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let victim = tmp.path().join("victim.json");
        fs::write(&victim, b"untouched").unwrap();
        symlink(&victim, store.path()).unwrap();
        assert!(matches!(
            store.load_all(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.upsert(
                AgentProviderId::Claude,
                "/tmp/repo",
                sample_entry("sess_1", Path::new("/tmp/repo"), 1)
            ),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            store.remove(AgentProviderId::Claude, "/tmp/repo"),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
        fs::remove_file(store.path()).unwrap();

        // Symlinked runtime_data_dir rejected
        let real_dir = tmp.path().join("real_runtime");
        fs::create_dir(&real_dir).unwrap();
        let sym_dir = tmp.path().join("sym_runtime");
        symlink(&real_dir, &sym_dir).unwrap();
        let sym_store = AgentSessionStore::new(sym_dir).unwrap();
        assert!(matches!(
            sym_store.load_all(),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
        assert!(matches!(
            sym_store.upsert(
                AgentProviderId::Codex,
                "/tmp/repo",
                sample_entry("sess_1", Path::new("/tmp/repo"), 1)
            ),
            Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
        ));
    }
}

#[test]
fn advisory_lock_serializes_concurrent_session_upserts() {
    let tmp = TempDir::new().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let store = Arc::new(AgentSessionStore::new(runtime_dir.clone()).unwrap());

    // Acquire lock on main thread to verify try_acquire returns None while held.
    let guard = AgentSessionsLock::acquire(&runtime_dir).unwrap();
    assert!(
        AgentSessionsLock::try_acquire(&runtime_dir)
            .unwrap()
            .is_none()
    );
    drop(guard);
    assert!(
        AgentSessionsLock::try_acquire(&runtime_dir)
            .unwrap()
            .is_some()
    );

    let workers = 6;
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::with_capacity(workers);
    for idx in 0..workers {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            let key = format!("/tmp/workspace-{idx}");
            let entry = sample_entry(&format!("ext-{idx}"), Path::new(&key), idx as u64 + 100);
            store.upsert(AgentProviderId::Codex, &key, entry).unwrap();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    let index = store.load_all().unwrap();
    assert_eq!(index.len(), workers);
    for idx in 0..workers {
        let key = format!("/tmp/workspace-{idx}");
        assert_eq!(
            index
                .get(AgentProviderId::Codex, &key)
                .map(|e| e.external_session_id.as_str()),
            Some(format!("ext-{idx}").as_str())
        );
    }
}
