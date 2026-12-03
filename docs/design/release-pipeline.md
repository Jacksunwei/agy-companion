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
- **npm** publishes the 5 `@agy-companion/<target>` binary packages first, then the `agy-companion` meta-package (`packages/npm/agy-companion/`) exposing `agy-companion` and `agyc` via `optionalDependencies`, all with Sigstore `--provenance`. The meta-package is published only after a bounded wait has confirmed that all five platform packages actually resolve from the registry, so `latest` never points at a version whose optional dependencies are still promoting (see [npm publish gate](#npm-publish-gate)).
- **PyPI** publishes the 5 prebuilt `py3-none-*` binary wheels with PEP 740 attestations and `verify-metadata: true` (no source distribution, because `companion-ui` and `companion-cli` embed workspace-root `ui/dist/index.html` and `plugin/*` at compile time).

## Supply-Chain Hardening

- **Immutable action pins:** Every `uses:` step in `.github/workflows/release.yml` is pinned to a 40-character Git commit SHA (kept up to date weekly via `.github/dependabot.yml`).
- **Least-privilege permissions & checkout hygiene:** Workflow-level `permissions: {}` with minimal per-job scopes (`contents: read` for verify/build/package-verify; `contents: write`, `id-token: write`, `attestations: write` for `github-release`; `contents: read`, `id-token: write` for `publish-npm` and `publish-pypi`). Every `actions/checkout` sets `persist-credentials: false`, and `setup-node` in `package-verify` and `publish-npm` sets `package-manager-cache: false` (and never sets `registry-url`).
- **Hermetic release builds:** Cargo caching (`Swatinem/rust-cache`) is intentionally omitted from `release.yml`, and `publish-npm` fails closed if bundled `npm < 11.5.1` (no runtime `npm install -g`).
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
    NPM["publish-npm<br/>env: npm (OIDC or temp 0600 NPM_TOKEN)"]
    PYPI["publish-pypi<br/>env: pypi (OIDC Trusted Publishing + PEP 740)"]

    V --> B --> P
    P -->|"tag push (publish=true)"| GH
    GH --> NPM
    GH --> PYPI
```

- **Dry-run verification:** Trigger `Release` via GitHub Actions `workflow_dispatch` with `dry_run: true` (the default) from `main`. Dry runs support both daily dev prereleases (`X.Y.Z-dev.N`, normalized by `maturin` to PEP 440 `X.Y.Z.devN` inside wheels while binaries report raw SemVer) and final releases (`X.Y.Z`), executing `verify`, all 5 `build` jobs, and `package-verify` (including real `linux-x64` npm and wheel install smoke tests) without creating a GitHub Release, public attestations, or publishing to npm/PyPI.
- **Live release (fail-closed on `-dev.N`):** Push a matching clean final SemVer tag `vX.Y.Z` (where `X.Y.Z` matches `Cargo.toml`, `plugin/plugin.json`, `packages/npm/agy-companion/package.json`, and `packages/python/pyproject.toml`). `scripts/package_release_asset.py resolve-release` and job-level `!contains(needs.verify.outputs.version, '-')` guards strictly refuse `publish: true` on any `-dev.N` version. `github-release`, `publish-npm`, and `publish-pypi` are idempotent on re-run.

### npm publish gate

npm accepts an upload before the version is resolvable, promotable, and served, so `npm publish` exiting 0 does not mean `npm install` will find the package. Publishing the meta-package in the same breath as the platform packages therefore risks moving `latest` onto a version whose `optionalDependencies` are still promoting, which breaks installs for those platforms until npm catches up.

`publish-npm` now runs in four phases:

1. Refuse to start when the tag predates what the registry already serves: if any package's `dist-tags.latest` is a newer SemVer than the version being released, the job exits before publishing, because publishing an older release must never move `latest` backwards.
2. Publish each `@agy-companion/<target>` package unless that version already resolves. A publish rejected with "previously staged" is recorded as pending, and "cannot publish over the previously published versions" as an already-published skip; both are matched on npm's message text, because a bare 403 also covers missing scope permissions, 2FA requirements and untrusted-publisher rejections. Every other error aborts the release.
3. Publish the `agy-companion` meta-package on the **`next`** dist-tag, never on `latest`, so a partially promoted release cannot reach users. Uploading it early surfaces packaging or provenance failures before the poll instead of after it.
4. Poll every 60 s (`NPM_PLATFORM_POLL_INTERVAL_SECS`, floored at 60 s because packuments are CDN-cached for 300 s) for up to 20 min (`NPM_PLATFORM_WAIT_SECS`). Each round requires, for every platform package, that the exact version resolves **and** its tarball is actually served (`npm view <pkg>@<version> dist.tarball` + `curl -fsSI`) — platform packages are consumed by exact version through `optionalDependencies`, so a dist-tag says nothing about whether an install can fetch them. Only then:

- confirm the meta-package itself both resolves and serves its tarball, so the promotion cannot fail on a still-staging version;
- promote with `npm dist-tag add agy-companion@<version> latest`, retrying a few times, and skip the promotion with a warning if `latest` already holds a newer version (so overlapping releases cannot move it backwards);
- assert that `latest` now reports the released version;
- remove `next` only if it still points at this version, so an overlapping run's staging pointer survives.

`@next` is a staging pointer, not a supported install channel: it can briefly name a version whose platform packages are still uploading. `latest` is only ever moved by this workflow, by the explicit promotion step above.

Any failure prints a `PACKAGE / VERSION / LATEST / NEXT / STATUS` table and exits non-zero **without** promoting: `latest` keeps its previous target and the `next` tag remains for inspection. Because a re-run still skips published packages and re-polls the rest, the job remains idempotent; the job timeout is 45 minutes so the internal deadline always fires before the runner kills the job. The platform loop and the meta loop share one absolute deadline, so the budget is spent once, not twice. Worst case is roughly 3 min of setup, tens of seconds per accepted publish, up to 20 min of polling and up to about 9 min of tarball and promotion retries — approximately 35-40 min against the 45-minute job timeout.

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
