#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::time::Duration;

use tempfile::TempDir;

use super::{AdoptUpgradeController, SelfExecReason, SelfExecTarget};

const VERSION: &str = "0.3.2-dev.1";

fn write_fake_binary(path: &Path, body: &str, mode: u32) {
    fs::write(path, body).expect("write fake binary");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod fake binary");
}

fn atomic_replace_binary(path: &Path, body: &str, mode: u32) {
    let staged = path.with_extension("staged");
    write_fake_binary(&staged, body, mode);
    fs::rename(&staged, path).expect("atomic rename fake binary");
}

fn version_script(version: &str) -> String {
    format!("#!/bin/sh\necho 'agy-companion {version}'\n")
}

fn write_plugin_manifest(plugin_dir: &Path, version: &str) {
    fs::write(
        plugin_dir.join("plugin.json"),
        format!(r#"{{"name":"agy-companion","version":"{version}"}}"#),
    )
    .expect("write plugin.json");
}

#[tokio::test]
async fn unchanged_startup_exe_returns_none() {
    let temp = TempDir::new().expect("tempdir");
    let plugin_dir = temp.path().join("plugin");
    fs::create_dir(&plugin_dir).expect("mkdir plugin");
    write_plugin_manifest(&plugin_dir, VERSION);

    let exe = temp.path().join("agy-companion");
    write_fake_binary(&exe, &version_script(VERSION), 0o755);

    let mut controller = AdoptUpgradeController::with_test_config(
        temp.path().join("config.json"),
        24141,
        VERSION.to_string(),
        Some(exe),
        Some(plugin_dir),
        Duration::ZERO,
    );

    assert_eq!(controller.tick(VERSION).await, None);
    assert_eq!(controller.tick(VERSION).await, None);
}

#[tokio::test]
async fn atomic_same_version_rebuild_respects_poll_interval_and_triggers_self_exec() {
    let temp = TempDir::new().expect("tempdir");
    let plugin_dir = temp.path().join("plugin");
    fs::create_dir(&plugin_dir).expect("mkdir plugin");
    write_plugin_manifest(&plugin_dir, VERSION);

    let exe = temp.path().join("agy-companion");
    write_fake_binary(&exe, &version_script(VERSION), 0o755);

    let mut controller = AdoptUpgradeController::with_test_config(
        temp.path().join("config.json"),
        24141,
        VERSION.to_string(),
        Some(exe.clone()),
        Some(plugin_dir),
        Duration::from_millis(60),
    );

    // First tick runs the initial plugin poll; binary is unchanged -> None.
    assert_eq!(controller.tick(VERSION).await, None);

    // Atomically replace binary with same version.
    atomic_replace_binary(&exe, &version_script(VERSION), 0o755);

    // Immediately after first tick, `!plugin_poll_due` -> None.
    assert_eq!(controller.tick(VERSION).await, None);

    // Once poll interval elapses, `plugin_poll_due` is true -> BinaryRebuilt.
    tokio::time::sleep(Duration::from_millis(75)).await;
    assert_eq!(
        controller.tick(VERSION).await,
        Some(SelfExecTarget {
            exe,
            reason: SelfExecReason::BinaryRebuilt,
        })
    );
}

#[tokio::test]
async fn transiently_missing_startup_exe_preserves_baseline_and_triggers_when_recreated() {
    let temp = TempDir::new().expect("tempdir");
    let plugin_dir = temp.path().join("plugin");
    fs::create_dir(&plugin_dir).expect("mkdir plugin");
    write_plugin_manifest(&plugin_dir, VERSION);

    let exe = temp.path().join("agy-companion");
    write_fake_binary(&exe, &version_script(VERSION), 0o755);

    let mut controller = AdoptUpgradeController::with_test_config(
        temp.path().join("config.json"),
        24141,
        VERSION.to_string(),
        Some(exe.clone()),
        Some(plugin_dir),
        Duration::ZERO,
    );

    // Unlink binary transiently -> fails closed, preserves baseline.
    fs::remove_file(&exe).expect("remove exe");
    assert_eq!(controller.tick(VERSION).await, None);

    // Recreate binary with matching version -> triggers BinaryRebuilt.
    write_fake_binary(&exe, &version_script(VERSION), 0o755);
    assert_eq!(
        controller.tick(VERSION).await,
        Some(SelfExecTarget {
            exe,
            reason: SelfExecReason::BinaryRebuilt,
        })
    );
}

#[tokio::test]
async fn non_executable_or_failing_rebuilt_binary_fails_closed_then_recovers() {
    let temp = TempDir::new().expect("tempdir");
    let plugin_dir = temp.path().join("plugin");
    fs::create_dir(&plugin_dir).expect("mkdir plugin");
    write_plugin_manifest(&plugin_dir, VERSION);

    let exe = temp.path().join("agy-companion");
    write_fake_binary(&exe, &version_script(VERSION), 0o755);

    let mut controller = AdoptUpgradeController::with_test_config(
        temp.path().join("config.json"),
        24141,
        VERSION.to_string(),
        Some(exe.clone()),
        Some(plugin_dir),
        Duration::ZERO,
    );

    // 1. Half-written / non-executable file (0o644) -> None.
    atomic_replace_binary(&exe, &version_script(VERSION), 0o644);
    assert_eq!(controller.tick(VERSION).await, None);

    // 2. Executable file that exits non-zero on `--version` -> None.
    atomic_replace_binary(&exe, "#!/bin/sh\nexit 1\n", 0o755);
    assert_eq!(controller.tick(VERSION).await, None);

    // 3. Valid matching rebuilt binary -> BinaryRebuilt.
    atomic_replace_binary(&exe, &version_script(VERSION), 0o755);
    assert_eq!(
        controller.tick(VERSION).await,
        Some(SelfExecTarget {
            exe,
            reason: SelfExecReason::BinaryRebuilt,
        })
    );
}

#[tokio::test]
async fn version_mismatched_rebuilt_binary_fails_closed() {
    let temp = TempDir::new().expect("tempdir");
    let plugin_dir = temp.path().join("plugin");
    fs::create_dir(&plugin_dir).expect("mkdir plugin");
    write_plugin_manifest(&plugin_dir, VERSION);

    let exe = temp.path().join("agy-companion");
    write_fake_binary(&exe, &version_script(VERSION), 0o755);

    let mut controller = AdoptUpgradeController::with_test_config(
        temp.path().join("config.json"),
        24141,
        VERSION.to_string(),
        Some(exe.clone()),
        Some(plugin_dir),
        Duration::ZERO,
    );

    // Replace binary with one reporting a different version while manifest still says VERSION.
    atomic_replace_binary(&exe, &version_script("9.9.9"), 0o755);
    assert_eq!(controller.tick(VERSION).await, None);
}

#[tokio::test]
async fn invalid_or_transiently_absent_plugin_manifest_fails_closed_even_when_binary_rebuilt() {
    let temp = TempDir::new().expect("tempdir");
    let plugin_dir = temp.path().join("plugin");
    fs::create_dir(&plugin_dir).expect("mkdir plugin");
    write_plugin_manifest(&plugin_dir, VERSION);

    let exe = temp.path().join("agy-companion");
    write_fake_binary(&exe, &version_script(VERSION), 0o755);

    let mut controller = AdoptUpgradeController::with_test_config(
        temp.path().join("config.json"),
        24141,
        VERSION.to_string(),
        Some(exe.clone()),
        Some(plugin_dir.clone()),
        Duration::ZERO,
    );

    // Observe valid manifest once so subsequent absence fails closed.
    assert_eq!(controller.tick(VERSION).await, None);

    // Rebuild binary, but corrupt plugin.json -> S6 fail-closed -> None.
    atomic_replace_binary(&exe, &version_script(VERSION), 0o755);
    fs::write(plugin_dir.join("plugin.json"), "{invalid-json").expect("corrupt manifest");
    assert_eq!(controller.tick(VERSION).await, None);

    // Remove plugin.json after previously valid manifest -> fail-closed -> None.
    fs::remove_file(plugin_dir.join("plugin.json")).expect("remove manifest");
    assert_eq!(controller.tick(VERSION).await, None);

    // Restore valid plugin.json -> baseline still preserved, now triggers BinaryRebuilt.
    write_plugin_manifest(&plugin_dir, VERSION);
    assert_eq!(
        controller.tick(VERSION).await,
        Some(SelfExecTarget {
            exe,
            reason: SelfExecReason::BinaryRebuilt,
        })
    );
}

#[tokio::test]
async fn missing_startup_baseline_never_triggers_self_exec_even_after_file_appears() {
    let temp = TempDir::new().expect("tempdir");
    let plugin_dir = temp.path().join("plugin");
    fs::create_dir(&plugin_dir).expect("mkdir plugin");
    write_plugin_manifest(&plugin_dir, VERSION);

    let exe = temp.path().join("agy-companion");
    // Do NOT create `exe` before constructing controller -> startup_exe_fingerprint is None.
    let mut controller = AdoptUpgradeController::with_test_config(
        temp.path().join("config.json"),
        24141,
        VERSION.to_string(),
        Some(exe.clone()),
        Some(plugin_dir),
        Duration::ZERO,
    );

    write_fake_binary(&exe, &version_script(VERSION), 0o755);
    assert_eq!(controller.tick(VERSION).await, None);
}

#[tokio::test]
async fn symlinked_startup_exe_detects_atomic_replacement_of_target() {
    let temp = TempDir::new().expect("tempdir");
    let plugin_dir = temp.path().join("plugin");
    fs::create_dir(&plugin_dir).expect("mkdir plugin");
    write_plugin_manifest(&plugin_dir, VERSION);

    let target_exe = temp.path().join("agy-companion.real");
    write_fake_binary(&target_exe, &version_script(VERSION), 0o755);

    let symlink_exe = temp.path().join("agy-companion");
    symlink(&target_exe, &symlink_exe).expect("symlink startup_exe");

    let mut controller = AdoptUpgradeController::with_test_config(
        temp.path().join("config.json"),
        24141,
        VERSION.to_string(),
        Some(symlink_exe.clone()),
        Some(plugin_dir),
        Duration::ZERO,
    );

    // Unchanged target -> None.
    assert_eq!(controller.tick(VERSION).await, None);

    // Atomically replace target behind symlink -> follows symlink -> BinaryRebuilt.
    atomic_replace_binary(&target_exe, &version_script(VERSION), 0o755);
    assert_eq!(
        controller.tick(VERSION).await,
        Some(SelfExecTarget {
            exe: symlink_exe,
            reason: SelfExecReason::BinaryRebuilt,
        })
    );
}
