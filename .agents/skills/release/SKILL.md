---
name: release
description: Manage agy-companion SemVer versions (X.Y.Z-dev.N vs X.Y.Z), run release dry-runs, prepare release PRs, tag vX.Y.Z, monitor release.yml, and verify GitHub Releases, PyPI, and npm. Not for local dev (use local-dev) or tests (use cuj-testing).
---

# Release Lifecycle & Publishing Runbook

Use this skill when managing `agy-companion` dev/release SemVer versions, running release dry-runs, preparing a release PR, checking OIDC & GitHub Environments, cutting and monitoring a `vX.Y.Z` tag, or verifying live published artifacts.

Related references:
- Architecture & one-time setup: [`docs/design/release-pipeline.md`](../../../docs/design/release-pipeline.md)
- Release workflow & changelog: [`.github/workflows/release.yml`](../../../.github/workflows/release.yml), [`CHANGELOG.md`](../../../CHANGELOG.md)
- PR & workflow policy: [`.agents/rules/workflow.md`](../../rules/workflow.md)

## 1. Versioning Model (`scripts/bump_version.py`)

All four synced manifests (`Cargo.toml`, `plugin/plugin.json`, `packages/npm/agy-companion/package.json` + 5 `@agy-companion/*` `optionalDependencies`, `packages/python/pyproject.toml`) and `Cargo.lock` share one SemVer parsed by [`scripts/versioning.py`](../../../scripts/versioning.py):

| Scenario | Transition | Command |
| --- | --- | --- |
| First dev PR after public release | `X.Y.Z` → `X.Y.(Z+1)-dev.0` (patch only) | `python3 -B scripts/bump_version.py` |
| Subsequent daily dev PR | `X.Y.Z-dev.N` → `X.Y.Z-dev.(N+1)` | `python3 -B scripts/bump_version.py` |
| Release-prep PR (patch / minor / major) | `X.Y.Z-dev.N` → `X.Y.Z` / `X.(Y+1).0` / `(X+1).0.0` | `python3 -B scripts/bump_version.py --release` \| `--part minor\|major` |
| Explicit override | Explicit `X.Y.Z` or `X.Y.Z-dev.N` | `python3 -B scripts/bump_version.py --set <ver>` |

Key invariants:
- **PEP 440 wheel normalization:** `maturin` normalizes `-dev.N` to `.devN` inside wheels while the Rust binary reports raw SemVer (`scripts/package_release_asset.py` bridges both via `versioning.to_pep440()`).
- **Fail-closed guards:** `release.yml` refuses live publishing on `-dev.N` (`!contains(needs.verify.outputs.version, '-')`), and `scripts/check.py` `[repo 6/7]` fails closed on final `X.Y.Z` releases if `ui/src/whats_new.json` lacks the active `MAJOR.MINOR` entry.
- **Authorization:** Pushing a live `v*` tag or publishing to GitHub Releases, npm, and PyPI requires explicit human authorization.

## 2. Optional Pre-Release Dry Run

Validate the full 5-target build and packaging pipeline on `main` without publishing:

```bash
gh workflow run release.yml --ref main -f dry_run=true
gh run list --workflow=release.yml --limit 5
gh run watch <run_id>
```

Expected positive signal: `verify`, all 5 `build` jobs, and `package-verify` succeed; all 4 publish jobs (`github-release`, `publish-npm-platform`, `publish-npm-meta`, `publish-pypi`) are **skipped**.

## 3. Release-Prep PR Checklist

1. Start from updated `main`:
   ```bash
   git checkout main && git pull --ff-only
   git checkout -b chore/release-vX.Y.Z
   ```
2. Promote the version across all 4 manifests + `Cargo.lock`:
   ```bash
   python3 -B scripts/bump_version.py --release      # patch release
   # or: python3 -B scripts/bump_version.py --part minor
   ```
   - Before cutting a `--part minor` release, run `python3 -B scripts/check.py --audit` (or `repo-hygiene` if asked) as a non-blocking doc/budget/monolith hygiene check.
3. Curate `CHANGELOG.md` from `git log "$(git describe --tags --abbrev=0)..HEAD" --oneline`: move `## [Unreleased]` items into `## [X.Y.Z] - YYYY-MM-DD` (user-facing copy only, no crate/CI jargon) and update the bottom `[Unreleased]` / `[X.Y.Z]` compare links.
4. Curate `ui/src/whats_new.json` (required for `--part minor`/`--part major` or missing/stale `X.Y`: explicit `prevLabel`, final `compareUrl`, `3–5` `"new"`/`"improved"` highlights) and rebuild the UI bundle:
   ```bash
   npm --prefix ui run build
   ```
5. Verify, commit (`chore(release): prepare vX.Y.Z release`, zero AI attribution), open PR, wait for green CI (`repo-checks` + `ubuntu`/`macos`/`windows`), squash-merge, and fast-forward `main`:
   ```bash
   ./scripts/agent_check.sh
   python3 -B scripts/check.py --profile repo --verify-ui-build
   ```

## 4. Pre-Tag Registry & OIDC Preflight

Before pushing a live `vX.Y.Z` tag, verify all GitHub Environments (`pypi`, `npm` protected to `v*.*.*`, zero static `NPM_TOKEN`), PyPI Trusted Publisher, and all 6 npm OIDC Trusted Publishers (noting npm's 48-hour unused activation expiry) against [`docs/design/release-pipeline.md#one-time-setup-github-pypi--npm`](../../../docs/design/release-pipeline.md#one-time-setup-github-pypi--npm).

## 5. Tagging, Monitoring & Idempotent Re-Runs

After explicit human authorization to publish live:

```bash
git checkout main && git pull --ff-only
ver="$(python3 -B -c "import tomllib, pathlib; print(tomllib.loads(pathlib.Path('Cargo.toml').read_text(encoding='utf-8'))['workspace']['package']['version'])")"
git tag -a "v${ver}" -m "Release v${ver}"
git push origin "v${ver}"
gh run list --workflow=release.yml --limit 5
gh run watch <run_id>
```

Idempotent recovery (`gh run rerun <run_id> --failed`): `github-release` uses `--clobber`, `publish-pypi` sets `skip-existing: true`, and `scripts/npm_publish.py` skips already-published `@agy-companion/*` versions while gating `publish-npm-meta` (direct `latest` — OIDC forbids `npm dist-tag`) until all 5 platform packages pass `platform_ready`.

### Troubleshooting npm OIDC & Registry Delays

| Symptom | Root Cause | Resolution |
| --- | --- | --- |
| `npm publish` exits `ENEEDAUTH` under OIDC | Trusted Publisher not saved, case-sensitive field mismatch (`Jacksunwei`, `agy-companion`, `release.yml`, `npm`), or **`Allow npm publish`** unchecked. | Check `https://www.npmjs.com/package/<pkg>/access`, ensure `Allow npm publish` is checked, and run `gh run rerun <run_id> --failed`. |
| `403 Forbidden` on `agy-companion` while `@agy-companion/*` succeeded | Stale `NPM_TOKEN` in GitHub `Settings → Environments → npm` overrides OIDC and lacks unscoped scope. | Delete `NPM_TOKEN` from `npm` environment (`gh secret list --env npm` empty), then rerun `--failed`. |
| npm prompts for Security Key only | npm requires WebAuthn passkeys/security keys for new 2FA enrollments. | Enroll a platform passkey (Mac Touch ID / Passwords / Chrome Password Manager) and re-save Trusted Publisher. |
| `npm view` / `npx` returns `404` or `ETARGET` right after publish | npm async package processing (~1–3 min) before `registry.npmjs.org` serves the version. | Wait ~2 min and verify via `npm view agy-companion dist-tags --registry=https://registry.npmjs.org/`. |

## 6. Post-Release Live Verification

Verify all three live channels after `release.yml` succeeds:

1. **GitHub Releases & SLSA Build Provenance:**
   ```bash
   verify_dir="$(mktemp -d)"
   gh release view "v${ver}" --repo Jacksunwei/agy-companion
   gh release download "v${ver}" --repo Jacksunwei/agy-companion -p "agy-companion-v${ver}-darwin-arm64.tar.gz" -p "checksums.txt" -D "${verify_dir}"
   gh attestation verify "${verify_dir}/agy-companion-v${ver}-darwin-arm64.tar.gz" --repo Jacksunwei/agy-companion
   gh attestation verify "${verify_dir}/checksums.txt" --repo Jacksunwei/agy-companion
   rm -rf "${verify_dir}"
   ```
   Expected: 6 assets present and `Verification succeeded!` on both checks.

2. **PyPI live install:** `uvx --refresh --default-index https://pypi.org/simple "agy-companion==${ver}" --version` → prints `agy-companion X.Y.Z`.

3. **npm live registry:** Confirm `dist-tags.latest == X.Y.Z` for `agy-companion` and all 5 `@agy-companion/*` packages on `--registry=https://registry.npmjs.org/`, and `npx -y --registry=https://registry.npmjs.org/ agy-companion@latest --version` → prints `agy-companion X.Y.Z`.
