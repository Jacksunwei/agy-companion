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
- **npm** publishes the 5 `@agy-companion/<target>` binary packages in parallel (`publish-npm-platform`, 5-target matrix with `fail-fast: false`), then publishes the `agy-companion` meta-package (`packages/npm/agy-companion/`) in downstream `publish-npm-meta` exposing `agy-companion` and `agyc` via `optionalDependencies`, all with Sigstore `--provenance`. `publish-npm-meta` starts only after all five platform jobs confirm their packages resolve from the registry and serve tarballs, so `latest` never points at a version whose optional dependencies are still promoting (see [npm publish gate](#npm-publish-gate)).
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

npm accepts an upload before the version is resolvable, promotable, and served, so `npm publish` exiting 0 does not mean `npm install` will find the package. Publishing the meta-package in the same breath as the platform packages therefore risks moving `latest` onto a version whose `optionalDependencies` are still promoting, which breaks installs for those platforms until npm catches up.

All npm staging, SemVer checks, failure classification, availability polling, and direct `latest` publishing live in `scripts/npm_publish.py` (covered offline by `scripts/test_npm_publish.py`) and run across two gated jobs:

1. **`publish-npm-platform` (5-target `ubuntu-latest` matrix, `fail-fast: false`, `timeout-minutes: 30`):**
   - Refuses to start if `@agy-companion/<target>`'s `dist-tags.latest` is a strictly newer SemVer than the version being released (so re-running an old tag can never move `latest` backwards).
   - Stages and publishes `@agy-companion/<target>` unless that exact version already resolves (`--prefer-online`). A publish rejected with `"previously staged"` / `E409` is recorded as `staged`, and `"cannot publish over the previously published"` / `"previously published version"` as `published`; both are matched on npm's message text before `E403`, because a bare `403` also covers missing scope permissions, 2FA requirements, and untrusted-publisher rejections (`forbidden`, which aborts immediately with the original exit code).
   - Polls every 60 s (`NPM_PLATFORM_POLL_INTERVAL_SECS`, floored at 60 s because packuments are CDN-cached for 300 s) for up to 20 min (`NPM_PLATFORM_WAIT_SECS`) until `platform_ready` confirms both exact version resolution and a servable tarball (`npm view <pkg>@<version> dist.tarball` + HTTP `HEAD` 2xx/3xx).
2. **`publish-npm-meta` (`needs: [verify, package-verify, github-release, publish-npm-platform]`, `if: success() && ...`, `timeout-minutes: 30`):**
   - Starts only after **all 5** `publish-npm-platform` matrix jobs pass `platform_ready`. With `fail-fast: false` on `publish-npm-platform`, a single platform failure isolates cleanly and `gh run rerun <run_id> --failed` only reruns the failed target job(s) and `publish-npm-meta`.
   - Runs the pre-publish monotonic SemVer guard against `dist-tags.latest` across all 5 `@agy-companion/*` packages and `agy-companion` (aborting without invoking `npm publish` if any `latest` is strictly newer), then runs a belt-and-braces `platform_ready` re-check across all 5 `@agy-companion/<target>` packages within `NPM_PLATFORM_WAIT_SECS` so `agy-companion` is never published if any platform tarball became unavailable or has not propagated to this runner's CDN POP.
   - Publishes `agy-companion` directly to the default **`latest`** dist-tag (no `--tag next` and no `npm dist-tag` mutations), polls `agy-companion` within the remaining shared `NPM_PLATFORM_WAIT_SECS` budget until it resolves and serves its tarball (`HEAD` 2xx/3xx), prints a 6-row `PACKAGE / VERSION / LATEST / STATUS` diagnostic table, and asserts `dist-tags.latest` points to this version (warning only if a strictly newer release concurrently took `latest`, failing closed if missing/older/unparseable or if the tarball never becomes servable).

> **Why direct `latest` instead of `--tag next` + `npm dist-tag add/rm`:** npm OIDC Trusted Publishing authorizes `npm publish` only and rejects `npm dist-tag add` / `npm dist-tag rm` mutations with `E401 Unauthorized` (observed on the live `v0.2.0` run). Because `latest` moves atomically at `npm publish` time and cannot be retracted via OIDC, all 5 platform packages must pass `platform_ready` in `publish-npm-platform` and again in `publish-npm-meta`'s belt-and-braces gate before `agy-companion` is published.

Any failure prints the `PACKAGE / VERSION / LATEST / STATUS` table and exits non-zero (aborting before publishing `agy-companion` if either the SemVer guard or the platform gate fails). Each job has a 30-minute timeout so its 20-minute internal `NPM_PLATFORM_WAIT_SECS` deadline always fires cleanly before the runner kills the job.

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

Daily development PRs advance the prerelease dev version (`X.Y.Z-dev.N` via `python3 -B scripts/bump_version.py`, bumping **patch** only) without triggering a live release. When ready to cut a public release (see [`.agents/skills/release/SKILL.md`](../../.agents/skills/release/SKILL.md) for the full preflight and post-release live verification runbook):

1. Open a release-prep PR promoting `X.Y.Z-dev.N` to final `X.Y.Z` (or bumping minor) and curating [`CHANGELOG.md`](../../CHANGELOG.md):
   ```bash
   git checkout -b chore/release-vX.Y.Z
   python3 -B scripts/bump_version.py --release      # patch release (e.g., 0.1.1-dev.N -> 0.1.1)
   # or: python3 -B scripts/bump_version.py --part minor  # minor release (e.g., 0.1.1-dev.N -> 0.2.0)
   # Move [Unreleased] highlights in CHANGELOG.md under [X.Y.Z] - YYYY-MM-DD and update compare links
   ./scripts/agent_check.sh
   ```
   Merge the PR to `main` once CI is green.

2. Tag `main` and push the tag to trigger `.github/workflows/release.yml`:
   ```bash
   git checkout main && git pull --ff-only
   ver="$(python3 -B -c "import tomllib, pathlib; print(tomllib.loads(pathlib.Path('Cargo.toml').read_text(encoding='utf-8'))['workspace']['package']['version'])")"
   git tag -a "v${ver}" -m "Release v${ver}"
   git push origin "v${ver}"
   ```

3. On the next development PR after tagging `vX.Y.Z`, running `python3 -B scripts/bump_version.py` automatically begins the next `X.Y.(Z+1)-dev.0` patch dev cycle.
