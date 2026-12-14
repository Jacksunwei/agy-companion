use std::path::{Path, PathBuf};

use companion_core::dev_debug::{
    DebugConfig, cleanup_expired_now, debug_cache_dir_for_config, debug_config_path_for_config,
};
use companion_core::{Config, CoreError};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::server::CompanionUiServer;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugConfigStatus {
    pub enabled: bool,
    pub ttl_secs: u64,
    pub config_path: String,
    pub cache_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetDebugConfigArgs {
    pub enabled: bool,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}

pub fn resolve_debug_paths(
    config_path: &Path,
    cfg: &Config,
) -> Result<(PathBuf, PathBuf), CoreError> {
    let debug_config_path = debug_config_path_for_config(config_path)?;
    let cache_dir = debug_cache_dir_for_config(cfg)?;
    Ok((debug_config_path, cache_dir))
}

pub async fn get_debug_config_status(
    debug_config_path: &Path,
    cache_dir: &Path,
) -> Result<DebugConfigStatus, String> {
    let cfg_path = debug_config_path.to_path_buf();
    let cache_dir_path = cache_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let cfg = DebugConfig::load_or_default(&cfg_path).map_err(|err| err.to_string())?;
        Ok(DebugConfigStatus {
            enabled: cfg.enabled,
            ttl_secs: cfg.ttl_secs,
            config_path: cfg_path.display().to_string(),
            cache_dir: cache_dir_path.display().to_string(),
        })
    })
    .await
    .map_err(|err| format!("get_debug_config_status task failed: {err}"))?
}

pub async fn set_debug_config_status(
    write_lock: &Mutex<()>,
    debug_config_path: &Path,
    cache_dir: &Path,
    args: SetDebugConfigArgs,
) -> Result<DebugConfigStatus, String> {
    let _guard = write_lock.lock().await;
    let cfg_path = debug_config_path.to_path_buf();
    let cache_dir_path = cache_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut cfg = DebugConfig::load_or_default(&cfg_path).map_err(|err| err.to_string())?;
        cfg.enabled = args.enabled;
        if let Some(ttl_secs) = args.ttl_secs {
            cfg.ttl_secs = ttl_secs;
        }
        cfg.save_secure(&cfg_path).map_err(|err| err.to_string())?;
        if let Err(err) = cleanup_expired_now(&cache_dir_path, cfg.ttl_secs) {
            tracing::debug!(
                error = %err,
                "debug cache TTL cleanup failed during set_debug_config_status"
            );
        }
        Ok(DebugConfigStatus {
            enabled: cfg.enabled,
            ttl_secs: cfg.ttl_secs,
            config_path: cfg_path.display().to_string(),
            cache_dir: cache_dir_path.display().to_string(),
        })
    })
    .await
    .map_err(|err| format!("set_debug_config_status task failed: {err}"))?
}

impl CompanionUiServer {
    pub async fn get_debug_config_status(&self) -> Result<DebugConfigStatus, String> {
        let cfg = self.load_config_blocking().await?;
        let (debug_config_path, cache_dir) =
            resolve_debug_paths(&self.config_path, &cfg).map_err(|err| err.to_string())?;
        get_debug_config_status(&debug_config_path, &cache_dir).await
    }

    pub async fn set_debug_config_status(
        &self,
        args: SetDebugConfigArgs,
    ) -> Result<DebugConfigStatus, String> {
        let cfg = self.load_config_blocking().await?;
        let (debug_config_path, cache_dir) =
            resolve_debug_paths(&self.config_path, &cfg).map_err(|err| err.to_string())?;
        set_debug_config_status(
            &self.debug_config_write_lock,
            &debug_config_path,
            &cache_dir,
            args,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    use companion_core::dev_debug::DEFAULT_DEBUG_TTL_SECS;
    use tempfile::TempDir;

    use super::*;
    use crate::tests::isolated_ui_server;

    #[tokio::test]
    async fn get_and_set_debug_config_status_persists_preserves_ttl_and_sweeps_expired() {
        let tmp = TempDir::new().expect("tmp");
        let debug_cfg_path = tmp.path().join("debug.json");
        let cache_dir = tmp.path().join("debug");
        let lock = Mutex::new(());

        // Missing debug.json returns defaults without creating the file.
        let initial = get_debug_config_status(&debug_cfg_path, &cache_dir)
            .await
            .expect("initial status");
        assert!(!initial.enabled);
        assert_eq!(initial.ttl_secs, DEFAULT_DEBUG_TTL_SECS);
        assert_eq!(initial.config_path, debug_cfg_path.display().to_string());
        assert_eq!(initial.cache_dir, cache_dir.display().to_string());
        assert!(!debug_cfg_path.exists());

        // Enable with explicit TTL.
        let enabled = set_debug_config_status(
            &lock,
            &debug_cfg_path,
            &cache_dir,
            SetDebugConfigArgs {
                enabled: true,
                ttl_secs: Some(60),
            },
        )
        .await
        .expect("enable");
        assert!(enabled.enabled);
        assert_eq!(enabled.ttl_secs, 60);
        assert!(debug_cfg_path.is_file());
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&debug_cfg_path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        // Seed one expired capture and one fresh capture inside cache_dir.
        fs::create_dir_all(&cache_dir).expect("mkdir debug");
        let expired_file = cache_dir.join("llm-debug-1-p1-000000-gemini.json");
        let fresh_file = cache_dir.join("llm-debug-2-p1-000001-gemini.json");
        fs::write(&expired_file, "{}\n").expect("write expired");
        fs::write(&fresh_file, "{}\n").expect("write fresh");
        let old_mtime = SystemTime::now() - Duration::from_secs(120);
        let expired_handle = fs::File::options()
            .write(true)
            .open(&expired_file)
            .expect("open expired");
        expired_handle
            .set_modified(old_mtime)
            .expect("set_modified");

        // Disable with ttl_secs = None -> preserves ttl_secs = 60 and sweeps expired file.
        let disabled = set_debug_config_status(
            &lock,
            &debug_cfg_path,
            &cache_dir,
            SetDebugConfigArgs {
                enabled: false,
                ttl_secs: None,
            },
        )
        .await
        .expect("disable");
        assert!(!disabled.enabled);
        assert_eq!(disabled.ttl_secs, 60);
        assert!(!expired_file.exists(), "expired debug file must be swept");
        assert!(fresh_file.exists(), "fresh debug file must remain");

        // Reject invalid ttl_secs == 0 without corrupting existing debug.json.
        let err = set_debug_config_status(
            &lock,
            &debug_cfg_path,
            &cache_dir,
            SetDebugConfigArgs {
                enabled: true,
                ttl_secs: Some(0),
            },
        )
        .await
        .expect_err("zero ttl must fail");
        assert!(err.contains("ttl_secs"));
        let reloaded = get_debug_config_status(&debug_cfg_path, &cache_dir)
            .await
            .expect("reload after error");
        assert!(!reloaded.enabled);
        assert_eq!(reloaded.ttl_secs, 60);
    }

    #[test]
    fn set_debug_config_args_rejects_unknown_fields() {
        let parsed: Result<SetDebugConfigArgs, _> =
            serde_json::from_str(r#"{"enabled":true,"extra":1}"#);
        assert!(parsed.is_err());
    }

    #[tokio::test]
    async fn server_debug_config_uses_isolated_usage_dir_and_sibling_debug_json() {
        let tmp = TempDir::new().expect("tmp");
        let cfg_path = tmp.path().join("config.json");
        let usage_dir = tmp.path().join("runtime").join("usage");
        let cfg = Config {
            usage_dir: Some(usage_dir),
            ..Default::default()
        };
        cfg.save_secure(&cfg_path).expect("save config");

        let server = isolated_ui_server(&tmp, cfg_path);
        let status = server
            .set_debug_config_status(SetDebugConfigArgs {
                enabled: true,
                ttl_secs: None,
            })
            .await
            .expect("server set debug config");

        assert!(status.enabled);
        assert_eq!(status.ttl_secs, DEFAULT_DEBUG_TTL_SECS);
        assert_eq!(
            status.config_path,
            tmp.path().join("debug.json").display().to_string()
        );
        assert_eq!(
            status.cache_dir,
            tmp.path()
                .join("runtime")
                .join("debug")
                .display()
                .to_string()
        );
    }
}
