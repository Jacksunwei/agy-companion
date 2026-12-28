use std::path::{Path, PathBuf};

use companion_ui::types::HostSurface;

use crate::process::{HostKind, find_host_ancestor};

use super::SidecarUiConfig;

pub const HOST_SURFACE_ENV: &str = "AGY_HOST_SURFACE";
pub const ANTIGRAVITY_APP_DATA_DIR_ENV: &str = "ANTIGRAVITY_APP_DATA_DIR";

fn parse_explicit_host_surface(raw: &str) -> Option<HostSurface> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("hub") {
        Some(HostSurface::HubSidecar)
    } else if trimmed.eq_ignore_ascii_case("desktop") {
        Some(HostSurface::DesktopSidecar)
    } else {
        None
    }
}

fn classify_app_data_dir_surface(raw: &str) -> Option<HostSurface> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized: PathBuf = Path::new(trimmed).components().collect();
    let dir_name = normalized.file_name().and_then(|n| n.to_str());
    #[cfg(not(windows))]
    let fallback_slash_buf;
    #[cfg(not(windows))]
    let dir_name = match dir_name {
        Some(name) if trimmed.contains('\\') => {
            let _ = name;
            fallback_slash_buf = Path::new(&trimmed.replace('\\', "/"))
                .components()
                .collect::<PathBuf>();
            fallback_slash_buf.file_name().and_then(|n| n.to_str())
        }
        other => other,
    };

    let name = dir_name?;
    if name.eq_ignore_ascii_case("antigravity-cli") {
        Some(HostSurface::HubSidecar)
    } else if name.eq_ignore_ascii_case("antigravity") {
        Some(HostSurface::DesktopSidecar)
    } else {
        None
    }
}

/// Pure host-surface classification from resolved runtime signals.
///
/// Precedence:
/// 1. `!has_web_port` -> `StandaloneBrowser`
/// 2. `explicit_override` equals `"hub"` / `"desktop"` (case-insensitive) -> `HubSidecar` / `DesktopSidecar`
/// 3. normalized `app_data_dir` `file_name()` (`"antigravity-cli"` -> `HubSidecar`, `"antigravity"` -> `DesktopSidecar`)
/// 4. `ancestor_kind == Some(HostKind::Hub)` -> `HubSidecar`
/// 5. Otherwise `DesktopSidecar`.
pub(crate) fn detect_sidecar_host_surface_from(
    has_web_port: bool,
    explicit_override: Option<&str>,
    app_data_dir: Option<&str>,
    ancestor_kind: Option<HostKind>,
) -> HostSurface {
    if !has_web_port {
        return HostSurface::StandaloneBrowser;
    }
    if let Some(surface) = explicit_override.and_then(parse_explicit_host_surface) {
        return surface;
    }
    if let Some(surface) = app_data_dir.and_then(classify_app_data_dir_surface) {
        return surface;
    }
    if ancestor_kind == Some(HostKind::Hub) {
        return HostSurface::HubSidecar;
    }
    HostSurface::DesktopSidecar
}

/// Detects the current sidecar host surface from process environment and parent ancestry.
pub fn detect_sidecar_host_surface() -> HostSurface {
    let has_web_port = SidecarUiConfig::from_env().is_some();
    let explicit_override = std::env::var(HOST_SURFACE_ENV).ok();
    let app_data_dir = std::env::var(ANTIGRAVITY_APP_DATA_DIR_ENV).ok();
    let ancestor_kind = find_host_ancestor().map(|h| h.kind);
    detect_sidecar_host_surface_from(
        has_web_port,
        explicit_override.as_deref(),
        app_data_dir.as_deref(),
        ancestor_kind,
    )
}
