# AGENTS.md: How Coding Agents Work in This Repo

This repo uses **Antigravity customization conventions** (`AGENTS.md` + `.agents/rules/` + `.agents/skills/`). Never add redundant root files like `GEMINI.md`.

## Repo Layout

| Path | Role |
| --- | --- |
| `AGENTS.md` | Canonical repo contract (single root entrypoint). |
| `README.md` | User overview, quickstarts, XDG/Windows paths, security summary. |
| `.agents/rules/` | `charter.md` (`always_on`: enforce `docs/CHARTER.md` & push back), `workflow.md` (`always_on`: PR auto-merge, TDD, secrets, docs), `engineering-craft.md` (`always_on`: root-cause & anti-slop), `product-ux.md` (`model_decision`: Aux Panel UX & catalogs). |
| `.agents/skills/` | On-demand skills: `cuj-testing/SKILL.md`, `local-dev/SKILL.md`, `release/SKILL.md`, `root-cause-engineering/SKILL.md`, `repo-hygiene/SKILL.md`, `rust-craft/SKILL.md`, Desktop-only `rename-session/SKILL.md`. |
| `Cargo.toml`, `Cargo.lock` | Rust workspace root (`edition = "2024"`, single SemVer source, Apache-2.0). |
| `crates/` | 5-crate Rust workspace (`#![forbid(unsafe_code)]`): `companion-core`, `companion-providers`, `companion-proxy`, `companion-ui`, `companion-cli`. |
| `ui/` | Vite + TypeScript + `vite-plugin-singlefile` Aux Panel UI (`mountApp()` in `ui/src/app.ts`, modular cards/actions `< 1,100` LOC, `tsconfig.tests.json` typecheck outside `ui/src/`), compiled to `ui/dist/index.html` (`< 512,000` B). |
| `plugin/` | 6-file Antigravity plugin bundle (`plugin.json`, `assets/logo.svg`, `sidecars/proxy/sidecar.json`, `scripts/run-companion.sh`, `skills/companion/SKILL.md`, `README.md`), embedded into `companion-cli`. |
| `packages/` | npm (`packages/npm/agy-companion/` + 5-target generator) and Python (`packages/python/` `maturin` `bindings = "bin"`) shims. |
| `e2e/` | Stdlib-only opaque-box Python 3 E2E & Chrome CDP UI smoke suite. Never read repo source/docs inside `e2e/`. |
| `scripts/` | Verification (`check.py`, `agent_check.sh`), versioning (`versioning.py`, `bump_version.py`), packaging/release (`check_plugin_logo.py`, `package_release_asset.py`, `npm_publish.py`), screenshots (`pr_screenshots.py`), local install (`dev_install.py`, `dev-install.sh`, `dev-install.ps1`), and unit tests. |
| `.github/` | PR template, Dependabot, `workflows/ci.yml`, `workflows/release.yml`. |
| `docs/` | Project Charter ([`docs/CHARTER.md`](docs/CHARTER.md)), canonical specs (`docs/design/`), ADRs (`docs/decisions/`), active proposals (`docs/proposals/`), assets (`docs/assets/`). Index: [`docs/README.md`](docs/README.md). |

## Verification Gates

State the expected positive success signal before running a gate, then confirm it in real output:

```bash
./scripts/agent_check.sh                                        # Primary gate (repo + clippy + tests + UI/script tests)
python3 -B scripts/check.py --profile repo --verify-ui-build    # CI repo-checks parity (Python 3.12+)
python3 -B scripts/check.py --audit                             # Read-only budget/docs/LOC diagnostic
cargo test --workspace                                          # Rust unit + integration tests
npm --prefix ui ci && npm --prefix ui run typecheck && npm --prefix ui test && npm --prefix ui run build
agy plugin validate --strict ./plugin                           # Plugin bundle validation
cargo build -p companion-cli && python3 -B e2e/run_e2e.py --suite all --workers 4 --binary target/debug/agy-companion --repo-root . -v
```

## Architecture & Security Invariants

All 5 Rust crates enforce `#![forbid(unsafe_code)]` (details: [`docs/design/architecture.md`](docs/design/architecture.md)):

| ID | Invariant | Enforced Contract |
| --- | --- | --- |
| **S1** | Loopback-only proxy | Bind exclusively to `127.0.0.1` / `localhost`; reject `0.0.0.0`, `::`, non-loopback hosts; re-verify `local_addr.ip() == LOCALHOST`; no `--host` flag. |
| **S2** | Secret redaction & `0600` | Return `RedactedConfig` only; quarantine `PROXY_PLACEHOLDER_API_KEY`; secrets in `0700` `auth/` (`0600` `{gemini,codex,ollama,openrouter,opencode-go}.json`); `deny_unknown_fields` + mutex `save_settings`; `/_api/*` requires `X-Sidecar-Token` (`401`) & `application/json` (`415`); atomic `0600` DB/config; `hyper`/`reqwest` capped at `INFO`; zero real `AIza...` keys. |
| **S3** | Upstream auth & SSRF | Header auth only (`x-goog-api-key` / `Authorization`, never `?key=`); require `https://` remotely (`http://` only for loopback); reject credentials, `\`, `..`, redirects (`Policy::none()`); retry read-only metadata RPCs only. |
| **S4** | Pass-through & zero compression | Pin `reqwest` with `default-features = false, features = ["rustls", "stream", "json", "http2"]` (never `gzip`/`brotli`/`deflate`/`zstd`); preserve Gemini bytes and tee `usageMetadata` without mutating stream bytes. |
| **S5** | UI zero-`innerHTML` & CSP | Safe DOM APIs (`createElement`, `textContent`, `replaceChildren`); no `innerHTML`/`eval`/`localStorage`/external tags; `fetch(` only in `ui/src/transport.ts` to `/_api/`; `ui/dist/index.html` `< 512,000` B; tests in `ui/tests/`. |
| **S6** | XDG + Windows & fail-closed I/O | Config: `--config` → `AGY_COMPANION_CONFIG` → `$XDG_CONFIG_HOME` → `~/.config` (`%APPDATA%`); Usage: `config.usage_dir` → `$XDG_DATA_HOME` → `~/.local/share` (`%LOCALAPPDATA%`); reject `..`, NUL, oversized files, symlinks/FIFOs via `fs_safe`. |
| **S7** | Minimal HTTP & body limits | Permit `GET`/`POST` only (`405` otherwise); reject malformed/`> 64 MiB` `Content-Length` upfront (`400`/`413`) + `64 MiB` stream cap; emit `nosniff` and `no-store`. |
| **S8** | Launcher, child & packaging | `run-companion.sh` scrubs proxy envs, checks versioned cache before `$PATH`, uses `cd -P --`, HTTPS + SHA-256, traversal checks; helper spawns scrub secrets + set live `current_dir`; npm uses `execFileSync` + 5-target allowlist; 4 manifests version-synced. |
| **S9** | Zero prompt/response retention | Never store, trace, cache, or log user prompts, completions, tool payloads, or conversation summaries on disk, in memory past request flight, or in default diagnostics ([`docs/CHARTER.md`](docs/CHARTER.md)). |

## Engineering Principles & Stop-and-Ask Triggers

1. **Design first & strict TDD:** Document boundary changes in `docs/design/` or `docs/decisions/`; write a failing test at the single owning layer ([`docs/design/testing-strategy.md`](docs/design/testing-strategy.md)) first. Never skip, delete, or weaken tests.
2. **Small, reversible changes:** Keep PRs focused and pure domain logic decoupled from I/O.
3. **Stop and ask the human when:** Changing core architecture, license, visibility, or external public contracts; adding paid/sensitive services, credentials, or major dependencies; or facing ambiguous material design choices.
