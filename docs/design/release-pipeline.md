---
status: canonical
last_verified: 2026-12-26
---

# Release Pipeline (GitHub Releases, npm & PyPI)

> **Companion Skill:** [`.agents/skills/release/SKILL.md`](../../.agents/skills/release/SKILL.md) (step-by-step release runbook, OIDC preflight, tagging, and live verification).

This document describes the automated release pipeline in [`.github/workflows/release.yml`](../../.github/workflows/release.yml) and the setup required on GitHub, PyPI, and npm before tagging a release.

## Distribution Channels & Target Matrix

Each release builds every native binary **once per target** via `PyO3/maturin-action` (`packages/python/pyproject.toml`, `bindings = "bin"`, `strip = true`), then reuses that exact stripped binary across all three distribution channels:

| Target | Rust Triple | Runner | Linux libc / macOS min | GitHub Release Asset | npm Package | PyPI Wheel |
| --- | --- | --- | --- | --- | --- | --- |
| `darwin-arm64` | `aarch64-apple-darwin` | `macos-latest` | macOS `>= 11.0` | `agy-companion-vX.Y.Z-darwin-arm64.tar.gz` | `@agy-companion/darwin-arm64` | `py3-none-macosx_11_0_arm64` |
| `darwin-x64` | `x86_64-apple-darwin` | `macos-15-intel` | macOS `>= 11.0` | `agy-companion-vX.Y.Z-darwin-x64.tar.gz` | `@agy-companion/darwin-x64` | `py3-none-macosx_11_0_x86_64` |
| `linux-x64` | `x86_64-unknown-linux-gnu` | `ubuntu-latest` | `manylinux_2_28` (glibc `>= 2.28`) | `agy-companion-vX.Y.Z-linux-x64.tar.gz` | `@agy-companion/linux-x64` | `py3-none-manylinux_2_28_x86_64` |
| `linux-arm64` | `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` | `manylinux_2_28` (glibc `>= 2.28`) | `agy-companion-vX.Y.Z-linux-arm64.tar.gz` | `@agy-companion/linux-arm64` | `py3-none-manylinux_2_28_aarch64` |
| `win32-x64` | `x86_64-pc-windows-msvc` | `windows-latest` | MSVC | `agy-companion-vX.Y.Z-win32-x64.zip` | `@agy-companion/win32-x64` | `py3-none-win_amd64` |

Additionally:

- **GitHub Releases** publishes deterministic archives (`gzip.GzipFile(filename="", mtime=0)` + PAX tar / fixed-epoch zip), sorted `checksums.txt` (`<sha256>  <filename>`) verified against `plugin/scripts/run-companion.sh`'s `verify_sha256` and `extract_verified_binary`, categorized release notes (`.github/release.yml`), and **SLSA Build Provenance** attestations via `actions/attest` (`gh release create --draft --verify-tag` → `gh release edit --draft=false`).
- **npm** publishes the 5 `@agy-companion/<target>` binary packages in parallel (`publish-npm-platform`, 5-target matrix with `fail-fast: false`), then publishes the `agy-companion` meta-package (`packages/npm/agy-companion/`) in downstream `publish-npm-meta` exposing `agy-companion` and `agyc` via `optionalDependencies`, all with Sigstore `--provenance`. `publish-npm-meta` starts only after all five platform jobs confirm their packages resolve from the registry and serve tarballs, so `latest` never points at a version whose optional dependencies are still promoting (see [npm publish gate](#npm-publish-gate)). At runtime, if a partial npm/npx install omits the optional platform binary on a final release, `packages/npm/agy-companion/bin/agy-companion.js` (`repairMissingBinary`) self-heals by fetching the exact `@agy-companion/<target>@<version>` into a private `0700` temp prefix (disabled via `AGY_COMPANION_NO_SELF_HEAL=1`).
- **PyPI** publishes the 5 prebuilt `py3-none-*` binary wheels with PEP 740 attestations and `verify-metadata: true` (no source distribution, because `companion-ui` and `companion-cli` embed workspace-root `ui/dist/index.html` and `plugin/*` at compile time).

## Supply-Chain Hardening

- **Immutable action pins:** Every `uses:` step in `.github/workflows/release.yml` is pinned to a 40-character Git commit SHA (kept up to date weekly via `.github/dependabot.yml`).
- **Least-privilege permissions & checkout hygiene:** Workflow-level `permissions: {}` with minimal per-job scopes (`contents: read` for verify/build/package-verify; `contents: write`, `id-token: write`, `attestations: write` for `github-release`; `contents: read`, `id-token: write` for `publish-npm-platform`, `publish-npm-meta`, and `publish-pypi`). Every `actions/checkout` sets `persist-credentials: false`, and `setup-node` in `package-verify`, `publish-npm-platform`, and `publish-npm-meta` sets `package-manager-cache: false` (and never sets `registry-url`).
- **Hermetic release builds:** Cargo caching (`Swatinem/rust-cache`) is intentionally omitted from `release.yml`, and `publish-npm-platform` / `publish-npm-meta` fail closed via `scripts/npm_publish.py check-npm-version` if bundled `npm < 11.5.1` (no runtime `npm install -g`).
- **Verifying SLSA Build Provenance:** After a live release, verify any downloaded GitHub Release archive or `checksums.txt` with GitHub CLI:
  ```bash
  gh attestation verify agy-companion-vX.Y.Z-darwin-arm64.tar.gz --repo Jacksunwei/agy-companion
  ```

## Pipeline Stages

```mermaid
flowchart LR
    V["verify<br/>4-way version parity, tag check,<br/>check.py --verify-ui-build, all tests"]
    B["build (5-target matrix)<br/>hermetic maturin build + extract binary +<br/>--version smoke test + deterministic archive"]
    P["package-verify<br/>checksums.txt, run-companion.sh + win32 zip verify,<br/>npm pack --json + install smoke, twine + venv smoke"]
    GH["github-release<br/>actions/attest SLSA provenance +<br/>atomic draft->publish gh release"]
    NPM_PLAT["publish-npm-platform (5-target matrix)<br/>fail-fast: false, env: npm (OIDC or temp 0600 NPM_TOKEN)<br/>publish + platform_ready gate"]
    NPM_META["publish-npm-meta<br/>env: npm (OIDC or temp 0600 NPM_TOKEN)<br/>platform re-gate -> publish latest -> poll tarball"]
    PYPI["publish-pypi<br/>env: pypi (OIDC Trusted Publishing + PEP 740)"]

    V --> B --> P
    P -->|"tag push (publish=true)"| GH
    GH --> NPM_PLAT --> NPM_META
    GH --> PYPI
```

- **Dry-run verification:** Trigger `Release` via GitHub Actions `workflow_dispatch` with `dry_run: true` (the default) from `main`. Dry runs support both daily dev prereleases (`X.Y.Z-dev.N`, normalized by `maturin` to PEP 440 `X.Y.Z.devN` inside wheels while binaries report raw SemVer) and final releases (`X.Y.Z`), executing `verify`, all 5 `build` jobs, and `package-verify` (including real `linux-x64` npm and wheel install smoke tests) without creating a GitHub Release, public attestations, or publishing to npm/PyPI.
- **Live release (fail-closed on `-dev.N`):** Push a matching clean final SemVer tag `vX.Y.Z` (where `X.Y.Z` matches `Cargo.toml`, `plugin/plugin.json`, `packages/npm/agy-companion/package.json`, and `packages/python/pyproject.toml`). `scripts/package_release_asset.py resolve-release` and job-level `success() && !contains(needs.verify.outputs.version, '-')` guards strictly refuse `publish: true` on any `-dev.N` version. `github-release`, `publish-npm-platform`, `publish-npm-meta`, and `publish-pypi` are idempotent on re-run.

### npm publish gate

`npm publish` returning 0 does not guarantee `optionalDependencies` are resolvable yet. Publishing `agy-companion` before all 5 `@agy-companion/<target>` packages serve tarballs would leave `latest` broken on slower CDN POPs.

All npm staging, SemVer guards, error classification, polling, and direct `latest` publishing live in `scripts/npm_publish.py` (tested offline by `scripts/test_npm_publish.py`) across two jobs:

1. **`publish-npm-platform` (5-target `ubuntu-latest` matrix, `fail-fast: false`, `timeout-minutes: 30`):**
   - Aborts if `@agy-companion/<target>` `dist-tags.latest` is strictly newer than the release version.
   - Publishes unless exact version already resolves (`--prefer-online`), classifying `"previously staged"` / `E409` (`staged`) and `"previously published"` (`published`) before `E403` (aborts immediately on `forbidden`).
   - Polls every `>= 60s` (`NPM_PLATFORM_POLL_INTERVAL_SECS`) up to `20m` (`NPM_PLATFORM_WAIT_SECS`) until `platform_ready` confirms version resolution and a servable tarball (`npm view <pkg>@<version> dist.tarball` + HTTP `HEAD` 2xx/3xx).
2. **`publish-npm-meta` (`needs: [verify, package-verify, github-release, publish-npm-platform]`, `timeout-minutes: 30`):**
   - Runs only after all 5 platform jobs pass `platform_ready`, re-checks `dist-tags.latest` monotonicity and `platform_ready` across all 5 targets, then publishes `agy-companion` directly to **`latest`** (npm OIDC Trusted Publishing authorizes `npm publish` only and rejects `npm dist-tag add/rm` with `E401`).
   - Polls `agy-companion` within `NPM_PLATFORM_WAIT_SECS` until resolvable and servable, printing a `PACKAGE / VERSION / LATEST / STATUS` diagnostic table and failing closed if missing, older, or unservable.

## One-Time Setup (GitHub, PyPI & npm)

### 1. GitHub Environments

Create two GitHub Environments under **Settings -> Environments** on `Jacksunwei/agy-companion`:

- `pypi`
- `npm`

Restrict both environments to protected tags (`v*.*.*`) under **Deployment branches and tags -> Selected branches and tags**.

### 2. PyPI Trusted Publishing (Zero Secrets)

In [PyPI `agy-companion` Publishing Settings](https://pypi.org/manage/project/agy-companion/settings/publishing/), add a **GitHub Actions** Trusted Publisher:

- **Owner:** `Jacksunwei`
- **Repository:** `agy-companion`
- **Workflow name:** `release.yml`
- **Environment name:** `pypi`

No `PYPI_API_TOKEN` secret is needed; PEP 740 attestations are uploaded automatically.

### 3. npm Organization & Trusted Publishing

1. All 6 npm packages (`agy-companion` and `@agy-companion/{darwin-arm64,darwin-x64,linux-x64,linux-arm64,win32-x64}`) are published under the **`@agy-companion`** organization since `v0.1.0` and use tokenless **OIDC Trusted Publishing** with **zero static `NPM_TOKEN` secret** in the `npm` GitHub Environment.
2. **Trusted Publisher settings (all 6 packages):**
   - On npmjs.com, under **Settings -> Trusted Publishers -> GitHub Actions** for `agy-companion` and all 5 `@agy-companion/*` packages:
     - **Organization / user:** `Jacksunwei`
     - **Repository:** `agy-companion`
     - **Workflow filename:** `release.yml`
     - **Environment name:** `npm`
     - **`Allow npm publish`** enabled (and **"Require two-factor authentication and disallow tokens"** enabled under **Publishing access**).
   - **48-hour activation rule:** npm expires a newly configured Trusted Publisher connection if no successful OIDC publish completes within **48 hours** of adding it. If adding or rotating a Trusted Publisher connection, configure it right before cutting the release tag.
3. **Bootstrap note (only when adding a brand-new platform target package):**
   npm Trusted Publishing (OIDC) can only be attached to packages that already exist on npm. If a future release adds a new `@agy-companion/<new-target>` package, temporarily add a short-lived Granular Access Token as `NPM_TOKEN` in the `npm` GitHub Environment for that single bootstrap release (the workflow writes it to a temporary `0600` `NPM_CONFIG_USERCONFIG`, unsets `NPM_TOKEN`, and publishes with `--provenance --access public`), then immediately attach the OIDC Trusted Publisher, delete `NPM_TOKEN`, and revoke the token.

## Cutting a Release

Daily dev PRs stay on `X.Y.(Z+1)-dev.N` via `python3 -B scripts/bump_version.py` (reserving quick bugfix patch releases directly from `main`) without triggering a live release. For final releases:

1. Open a release-prep PR via `python3 -B scripts/bump_version.py --part minor` (standard default; use `--release` only for quick patch bugfixes, or `--part major` for major bumps), curate [`CHANGELOG.md`](../../CHANGELOG.md) and `ui/src/whats_new.json`, rebuild `ui/dist/index.html`, pass `./scripts/agent_check.sh` and CI, and squash-merge to `main`.
2. Push an annotated tag `vX.Y.Z` matching all 4 synced manifests to trigger `.github/workflows/release.yml`.

See [`.agents/skills/release/SKILL.md`](../../.agents/skills/release/SKILL.md) for the exact step-by-step release runbook, optional `dry_run: true` dispatch, OIDC verification, and post-release smoke checks.
