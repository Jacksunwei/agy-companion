# AGENTS.md: How Coding Agents Work in This Repo

This repo uses **Antigravity customization conventions** (`AGENTS.md` + `.agents/rules/` + `.agents/skills/`). Never add redundant root files like `GEMINI.md`.

## Repo Layout

| Path | Role |
| --- | --- |
| `AGENTS.md` | Canonical repo contract (single root entrypoint). |
| `README.md` | User overview, quickstarts, paths, security summary. |
| `.agents/rules/` | Rules: `charter.md`, `workflow.md`, `engineering-craft.md` (`always_on`); `product-ux.md` (`model_decision`). |
| `.agents/skills/` | On-demand skills: `cuj-testing`, `local-dev`, `gist-media`, `release`, `root-cause-engineering`, `repo-hygiene`, `rust-craft`, `rename-session`, `local-cleanup`. |
| `Cargo.toml`, `Cargo.lock` | Rust workspace root (`edition = "2024"`, single SemVer source, Apache-2.0). |
| `crates/` | 5 `#![forbid(unsafe_code)]` Rust crates (`companion-{core,providers,proxy,ui,cli}`). |
| `ui/` | Vite + TS singlefile Aux Panel UI (`ui/src/app.ts` `mountApp()`, `tsconfig.tests.json`), built to `ui/dist/index.html` (`< 512,000` B). |
| `plugin/` | 9-file Antigravity plugin bundle (manifest, logo, MCP config, sidecar, launcher, 3 skills, README), embedded in `companion-cli`. |
| `packages/` | npm (`packages/npm/agy-companion/` + 5-target generator) and Python (`packages/python/` `maturin` bin) shims. |
| `e2e/` | Stdlib-only opaque-box Python 3 E2E & Chrome CDP UI smoke suite (never read repo source/docs inside `e2e/`). |
| `scripts/` | Checks (`check.py`, `agent_check.sh`), versioning/release, screenshots (`pr_screenshots.py`), dev install, unit tests. |
| `.github/` | PR template, Dependabot, `ci.yml`, `release.yml`. |
| `docs/` | Charter ([`docs/CHARTER.md`](docs/CHARTER.md)), specs (`docs/design/`), ADRs (`docs/decisions/`), proposals (`docs/proposals/`), assets. Index: [`docs/README.md`](docs/README.md). |

## Verification Gates

State the expected positive success signal before running a gate, then confirm it in real output:

```bash
./scripts/agent_check.sh                                        # Primary gate (repo + clippy + tests + UI/script tests)
python3 -B scripts/check.py --profile repo --verify-ui-build    # CI repo-checks parity (Python 3.12+)
python3 -B scripts/check.py --audit                             # Read-only budget/docs/LOC diagnostic
cargo test --workspace                                          # Rust tests
npm --prefix ui ci && npm --prefix ui run typecheck && npm --prefix ui test && npm --prefix ui run build
agy plugin validate --strict ./plugin                           # Plugin validation
cargo build -p companion-cli && python3 -B e2e/run_e2e.py --suite all --workers 4 --binary target/debug/agy-companion --repo-root . -v
```

## Architecture & Security Invariants

All 5 Rust crates enforce `#![forbid(unsafe_code)]` (details: [`docs/design/architecture.md`](docs/design/architecture.md)):

| ID | Invariant | Enforced Contract |
| --- | --- | --- |
| **S1** | Loopback-only proxy | Bind only `127.0.0.1` / `localhost`; reject `0.0.0.0`, `::`, non-loopback; re-verify `local_addr.ip() == LOCALHOST`; no `--host`. |
| **S2** | Secret redaction & `0600` | `RedactedConfig` only; quarantine `PROXY_PLACEHOLDER_API_KEY`; `0700` `auth/` (`0600` `{gemini,codex,ollama,openrouter,opencode-go}.json`); `deny_unknown_fields` + mutex `save_settings`; `/_api/*` requires `X-Sidecar-Token` (`401`) & `application/json` (`415`); atomic `0600` DB/config; `hyper`/`reqwest` `INFO` cap; zero real `AIza...` keys. |
| **S3** | Upstream auth & SSRF | Header auth only (`x-goog-api-key` / `Authorization`, never `?key=`); `https://` remotely (`http://` loopback only); reject creds, `\`, `..`, redirects (`Policy::none()`); retry read-only metadata RPCs only. |
| **S4** | Canonical Gemini dialect & zero compression | Pin `reqwest` (`default-features = false`, `rustls`, `stream`, `json`, `http2`; never `gzip`/`brotli`/`deflate`/`zstd`); deterministic canonical Gemini normalization (`BTreeMap`), `agyc:aistudio:v1:` thought isolation, zero-copy non-signature SSE fast-path, incremental streaming, and `usageMetadata` tee. |
| **S5** | UI zero-`innerHTML` & CSP | Safe DOM (`createElement`, `textContent`, `replaceChildren`); no `innerHTML`/`eval`/`localStorage`/external tags; `fetch(` only in `ui/src/transport.ts` to `/_api/`; `ui/dist/index.html` `< 512,000` B; tests in `ui/tests/`. |
| **S6** | XDG + Windows & fail-closed I/O | Config: `--config` → `AGY_COMPANION_CONFIG` → `$XDG_CONFIG_HOME` → `~/.config` (`%APPDATA%`); Usage: `config.usage_dir` → `$XDG_DATA_HOME` → `~/.local/share` (`%LOCALAPPDATA%`); reject `..`, NUL, oversized files, symlinks/FIFOs via `fs_safe`. |
| **S7** | Minimal HTTP & body limits | `GET`/`POST` only (`405` otherwise); reject malformed/`> 64 MiB` `Content-Length` (`400`/`413`) + `64 MiB` stream cap; emit `nosniff`, `no-store`. |
| **S8** | Launcher, child & packaging | `run-companion.sh` scrubs proxy envs, checks versioned cache before `$PATH`, uses `cd -P --`, HTTPS + SHA-256, traversal checks; helper spawns scrub secrets + set live `current_dir`; npm uses `execFileSync` + 5-target allowlist; 4 manifests version-synced. |
| **S9** | Zero prompt/response retention | Never store, trace, cache, or log prompts, completions, tool payloads, or conversation summaries on disk, in memory past flight, or in default diagnostics ([`docs/CHARTER.md`](docs/CHARTER.md)). |

## Engineering Principles & Stop-and-Ask Triggers

1. **Design first & strict TDD:** Document boundary changes in `docs/design/` or `docs/decisions/`; write failing tests at the single owning layer ([`docs/design/testing-strategy.md`](docs/design/testing-strategy.md)) first; never skip, delete, or weaken tests.
2. **Small, reversible changes:** Keep PRs focused and pure domain logic decoupled from I/O.
3. **Stop and ask the human when:** Changing core architecture, license, visibility, or public contracts; adding paid/sensitive services, credentials, or major deps; or facing ambiguous material design choices.
