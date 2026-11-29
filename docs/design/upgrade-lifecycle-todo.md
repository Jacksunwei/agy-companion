# User Version Upgrades & Lifecycle

> **Status:** Sleep-resilient hourly update detection, morphing header action pill (`Check for updates` → `Update Available` / `Update`), direct 1-click `npx`/`uvx` upgrades with Unix `execve` + panel auto-reload, live Settings → Advanced hourly opt-out, and sidecar disconnect/`401` recovery are implemented. Remaining follow-ups are tracked below.

## Problem Statement

Users have two coupled install surfaces that can drift out of sync:
1. The native `agy-companion` binary (installed via npm, PyPI, curl/Homebrew, or cached by the plugin launcher).
2. The Antigravity plugin bundle (`~/.gemini/config/plugins/agy-companion/`).

## Implemented

1. **Single version source of truth:** Workspace `Cargo.toml` version drives `plugin/plugin.json`, `packages/npm/agy-companion/package.json`, and `packages/python/pyproject.toml`, verified by `scripts/agent_check.sh`.
2. **Versioned config:** Config file carries `schema_version = 1` from day 1 for safe forward migrations.
3. **Skew detection:** `GET /health` returns `{ "version": "...", "protocol_version": 1 }`. `agy-companion doctor` and the Aux Panel Settings UI compare running proxy version against plugin manifest version and surface a clear warning on mismatch (suppressed during active in-panel upgrades).
4. **Sleep-resilient update checks, morphing header UX & one-click upgrade:** Install channel (`npx`/`uvx`/`direct`/`local`) persisted in locked v2 `update-state.json` with `ETag`/`304` and dual-clock wake-jump detection (`1h ± 10%` jittered cadence, wake-grace & transient retry ladder, multi-window lock/merge); morphing Aux Panel header pill (`Check for updates` on wide panes → direct 1-click `Update Available` / `Update` on `npx`/`uvx`, copyable fallback command for `direct`/`local`), honest `#version-popover` freshness & failure copy, live **Settings → Advanced** `Auto-check for updates` toggle (`check_for_updates` keeps manual checks working, separate from `AGY_COMPANION_NO_UPDATE_CHECK=1` / `CI` hard-disable), detached upgrade with `start_token`-verified `upgrade.lock` and dual-clock timeout, Unix `execve` + sleep-safe panel auto-reload, and sidecar `401` / disconnect recovery banners.

## Remaining Follow-Ups

1. **Windows sidecar self-convergence after bootstrap upgrade:** macOS/Linux sidecars converge in-place via POSIX `execve` (`CommandExt::exec` in `crates/companion-cli/src/serve.rs`), keeping the same PID and re-binding `ANTIGRAVITY_SIDECAR_WEB_PORT` with zero error toast. Windows lacks `execve` (`CreateProcess` always creates a new PID), so the Windows sidecar currently stays alive on `vOld` under `#[cfg(not(unix))]` (showing a green `✓ Updated to {version}` header pill) until Antigravity reloads/restarts. Follow-up: verify whether Antigravity's `SidecarManager` (`"restart_policy": "on-failure"`) silently respawns without showing a user-facing error toast when a Windows sidecar exits non-zero after confirming `/health` converged to `vNext`, and enable automatic Windows sidecar convergence if clean.
2. **Automated `schema_version` config migrations** (`v1 -> v2`, etc.) with pre-migration backup.
