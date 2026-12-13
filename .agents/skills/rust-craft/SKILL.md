---
name: rust-craft
description: Repo-specific Rust 2024 architecture, module layout, sibling tests.rs placement, Tokio async/lock discipline, and zero-unsafe error boundaries across crates/. Not for test layer ownership (cuj-testing) or periodic audits (repo-hygiene).
---

# Rust Craft & Concurrency Guide (`agy-companion`)

Use this skill when designing, writing, or refactoring Rust modules across the 5 workspace crates (`companion-core`, `companion-providers`, `companion-proxy`, `companion-ui`, `companion-cli`).

## 1. Module Layout & Test Placement

- **Directory modules over monoliths:** When a file grows past `~1,200` prod LOC with distinct responsibilities (e.g., storage vs. HTTP vs. background worker), split it into a directory module (`<feature>/{mod.rs, ...}`) with `pub(crate)` internal seams and intentional `mod.rs` re-exports.
- **Three-tier Rust test placement:**
  - **Same-file inline (`#[cfg(test)] mod tests { ... }`):** Only for small (`< ~150` LOC) localized tests of pure helpers or invariants.
  - **Sibling `tests.rs` (`foo/{mod.rs, tests.rs}` with `#[cfg(test)] mod tests;`):** Default once unit tests exceed `~150–200` LOC. Keeps production files readable, preserves private-item access (no `pub` leakage), and compiles into the crate's single `--lib` test binary. Avoid `#[path = "..."]`.
  - **Top-level `tests/`:** Reserved for consolidated black-box integration harnesses (one entry file + submodules like `crates/companion-cli/tests/cli_integration.rs`) to avoid per-file Cargo link overhead.
- **Keep pure domain logic in `companion-core`:** Never pull `axum`, `reqwest`, or CLI I/O into `companion-core`; keep `sqlite` behind the optional `sqlite` feature flag.
- **Provider routing boundary ([ADR 0003](../../../docs/decisions/0003-canonical-model-routing-slug.md)):** Decode inbound `/v1beta/models/<slug>:<action>` paths once at `routes/gemini.rs` via `companion_core::parse_routing_slug()` and dispatch with an exhaustive `match routed.target.provider`. Add new providers as a `ProviderId` variant in `companion-core/src/models/routing/` rather than extending `parse_legacy_slug()` or adding cross-provider collision checks.

## 2. Tokio Async & Lock Discipline

- **Offload blocking work:** Wrap SQLite queries, filesystem walks/atomic writes, `flock` waits, and subprocess/PID inspections in `tokio::task::spawn_blocking` when called from async handlers.
- **Never hold `std::sync::Mutex` across `.await`:** Use `std::sync::Mutex` only for short, in-memory critical sections (extracting/cloning data before awaiting). Use `tokio::sync::Mutex` only when serialization must span I/O (e.g., `config_write_lock`, OAuth refresh, hot-reload).
- **Document and obey lock ordering:** When acquiring multiple locks (e.g., `integration_write_lock` → `config_write_lock`, or `UpdateCheckLock` → `UpdateStateLock`), always acquire in the documented order to prevent deadlocks.
- **Bounded channels & graceful drain:** Use bounded `tokio::sync::mpsc::channel(N)` for background writers (e.g., quota/telemetry pipelines) with explicit shutdown draining and `watch::Receiver<bool>` cancellation.

## 3. Zero-Unsafe, Security & Error Boundaries

- **`#![forbid(unsafe_code)]` everywhere:** No `unsafe`, no process-wide `std::env::set_var` (pass explicit env maps / DI structs instead).
- **Typed errors without secret leakage:** Define structured `thiserror` error enums per crate (`CoreError`, `ProviderError`, `UiError`, `CliError`). Wrap secrets in `SecretString`, `ApiKey`, or `CsrfToken` so `Debug` always redacts; never format raw keys, tokens, or user emails into error strings or `tracing` logs.
- **Fail-closed I/O & HTTP:** Route all config, auth, and runtime file operations through `companion_core::fs_safe` (symlink/FIFO rejection, bounded reads, atomic temp+rename). Never panic (`unwrap()` / `expect()`) on untrusted input, network responses, or filesystem errors in production paths.
- **Zero-compression HTTP clients (S4):** Use the workspace-pinned `reqwest` (`default-features = false, features = ["rustls", "stream", "json", "http2"]`), `Policy::none()` redirects, and explicit connect/read timeouts.

## 4. Pre-PR Rust Verification

- Run `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all -- --check` (both run inside `./scripts/agent_check.sh`).
- Prefer borrowing (`&str`, `&[T]`) over unnecessary `.clone()` on hot proxy/SSE paths, and keep streaming buffers strictly bounded.
