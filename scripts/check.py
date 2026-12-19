#!/usr/bin/env python3
"""Unified cross-platform verification runner for agy-companion.

Profiles:
  --profile repo : OS-independent hygiene, secrets, commits, shell syntax,
                   4-way version/packaging sync, rustfmt, UI S5/bundle gate,
                   5 static hermeticity & S3/S4 guards, and plugin manifest/SVG checks.
  --profile os   : OS-dependent runtime checks (cargo clippy, cargo test,
                   UI behavioral tests, SVG validator unit tests, and optional
                   parallel opaque-box E2E via --with-e2e).
  --profile all  : Both repo and os checks (default; invoked by scripts/agent_check.sh).
"""

from __future__ import annotations

import argparse
import datetime
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import versioning  # noqa: E402
from checks.docs_audit import (  # noqa: E402, F401
    AGENTS_ALWAYS_ON_ADVISORY_BYTES,
    AGENTS_ALWAYS_ON_MAX_BYTES,
    ENFORCE_AGENTS_BUDGETS,
    ENFORCE_DOCS_LIFECYCLE,
    SKILL_DESC_ADVISORY_BYTES,
    SKILL_DESC_MAX_BYTES,
    SKILL_DESC_TOTAL_ADVISORY_BYTES,
    SKILL_DESC_TOTAL_MAX_BYTES,
    SKILL_FILE_MAX_BYTES,
    _audit_readme_table_cells,
    _collect_agents_budget_stats,
    _collect_loc_leaderboard,
    _is_valid_iso_date,
    _parse_yaml_frontmatter,
    _validate_agents_layout,
    _validate_docs_lifecycle,
    _validate_markdown_relative_links,
)
from checks.hermeticity import (  # noqa: E402, F401
    ENV_EXAMPLE_RE,
    FORBIDDEN_TRACKED_RE,
    GOOGLE_API_KEY_PATTERN,
    UI_ALLOWED_SIDECAR_FETCH_RE,
    UI_BUNDLE_EXT_FETCH_RE,
    UI_EXTERNAL_TAG_RE,
    UI_FETCH_RE,
    UI_S5_SINK_RE,
    UNSAFE_JS_RE,
    _extract_cfg_test_spans,
    _is_ai_attribution_line,
    _run_static_hermeticity_guards,
    _scan_dir_regex,
    _scan_file_regex,
)
from checks.manifests import (  # noqa: E402, F401
    MAX_UI_BUNDLE_BYTES,
    _parse_toml_value,
    _parse_toml_value_text,
    _validate_generated_platform_pkgs,
    _validate_manifests_and_py_compile,
    _validate_readme_absolute_urls,
    _validate_whats_new_manifest,
)


class CheckRunner:
    def __init__(self, repo_root: pathlib.Path, verify_ui_build: bool, with_e2e: bool) -> None:
        self.repo_root = repo_root.resolve()
        self.verify_ui_build = verify_ui_build
        self.with_e2e = with_e2e
        self.failures = 0

    def pass_(self, msg: str) -> None:
        print(f"PASS {msg}", flush=True)

    def fail(self, msg: str, details: list[str] | None = None) -> None:
        print(f"FAIL {msg}", flush=True)
        if details:
            for line in details:
                print(f"  - {line}", flush=True)
        self.failures += 1

    def tool(self, name: str) -> str | None:
        return shutil.which(name)

    def _cmd_env(self, c_locale: bool = False) -> dict[str, str]:
        env = os.environ.copy()
        if c_locale and os.name != "nt":
            env["LC_ALL"] = "C"
        return env

    def run_capture(
        self,
        cmd: list[str],
        *,
        cwd: pathlib.Path | None = None,
        c_locale: bool = False,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            cmd,
            cwd=str(cwd or self.repo_root),
            env=self._cmd_env(c_locale=c_locale),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )

    def run_stream(
        self,
        cmd: list[str],
        *,
        cwd: pathlib.Path | None = None,
    ) -> int:
        proc = subprocess.run(
            cmd,
            cwd=str(cwd or self.repo_root),
            env=self._cmd_env(),
            check=False,
        )
        return proc.returncode

    def is_executable(self, path: pathlib.Path) -> bool:
        if os.name != "nt":
            return os.access(path, os.X_OK)
        git = self.tool("git")
        if not git:
            return True
        rel = path.relative_to(self.repo_root).as_posix()
        proc = self.run_capture([git, "ls-files", "--stage", "--", rel])
        if proc.returncode != 0 or not proc.stdout.strip():
            return True
        mode = proc.stdout.strip().split()[0]
        return mode == "100755"

    def resolve_commit_range(self, git: str) -> str:
        rev_range = "HEAD"
        verify = self.run_capture([git, "rev-parse", "--verify", "origin/main"])
        if verify.returncode == 0:
            mb = self.run_capture([git, "merge-base", "origin/main", "HEAD"])
            head = self.run_capture([git, "rev-parse", "HEAD"])
            base = mb.stdout.strip()
            head_sha = head.stdout.strip()
            if mb.returncode == 0 and head.returncode == 0 and base and base != head_sha:
                rev_range = f"{base}..HEAD"
        return rev_range

    # ------------------------------------------------------------------
    # Repo checks (OS-independent)
    # ------------------------------------------------------------------

    def check_governance_files(self, tag: str) -> None:
        required = (
            "LICENSE",
            "AGENTS.md",
            ".agents/rules/workflow.md",
            ".github/PULL_REQUEST_TEMPLATE.md",
        )
        missing = [f for f in required if not (self.repo_root / f).is_file()]
        if missing:
            self.fail(f"{tag} Governance files: missing {' '.join(missing)}")
            return
        if (self.repo_root / "GEMINI.md").is_file():
            self.fail(
                f"{tag} Governance files: redundant GEMINI.md present "
                "(use AGENTS.md + .agents/rules/)"
            )
            return

        agent_errors, agent_advisories = _validate_agents_layout(
            self.repo_root, enforce_budgets=ENFORCE_AGENTS_BUDGETS
        )
        link_errors = _validate_markdown_relative_links(self.repo_root)
        docs_errors = _validate_docs_lifecycle(self.repo_root)

        for advisory in agent_advisories:
            print(f"NOTE {tag} {advisory}", flush=True)
        if not ENFORCE_DOCS_LIFECYCLE and docs_errors:
            print(
                f"NOTE {tag} Docs lifecycle (advisory, gated off): {len(docs_errors)} finding(s) "
                "(run 'python3 -B scripts/check.py --audit' for details)",
                flush=True,
            )

        all_errors = [*agent_errors, *link_errors]
        if ENFORCE_DOCS_LIFECYCLE:
            all_errors.extend(docs_errors)

        if all_errors:
            self.fail(
                f"{tag} Governance files: validation failed ({len(all_errors)} issue(s))",
                all_errors,
            )
            return

        self.pass_(
            f"{tag} Governance files: all {len(required)} required files present, "
            ".agents/ frontmatter valid, and 0 broken relative Markdown links "
            "(Antigravity-native layout)"
        )

    def check_tracked_hygiene_and_secrets(self, tag: str) -> None:
        git = self.tool("git")
        if not git:
            self.fail(f"{tag} Tracked file hygiene & secret scan: git not found on PATH")
            return

        failed = False

        # 2a. Forbidden tracked filenames (incl. __pycache__/ and *.py[cod])
        ls_proc = self.run_capture([git, "ls-files"], c_locale=True)
        if ls_proc.returncode != 0:
            self.fail(f"{tag} Tracked file hygiene & secret scan: git ls-files failed")
            return

        forbidden_hits = [
            line
            for line in ls_proc.stdout.splitlines()
            if line and FORBIDDEN_TRACKED_RE.search(line) and not ENV_EXAMPLE_RE.search(line)
        ]
        if forbidden_hits:
            self.fail(
                f"{tag} Tracked file hygiene & secret scan: forbidden files tracked in git",
                forbidden_hits,
            )
            failed = True

        # 2b. Real Google API key secret scan (39-char AIza...) — NEVER echo matched key values!
        wt_proc = self.run_capture(
            [git, "grep", "-I", "-l", "-E", "--", GOOGLE_API_KEY_PATTERN],
            c_locale=True,
        )
        if wt_proc.returncode > 1:
            self.fail(
                f"{tag} Tracked file hygiene & secret scan: "
                f"git grep failed (exit {wt_proc.returncode})"
            )
            failed = True
        elif wt_proc.returncode == 0 and wt_proc.stdout.strip():
            self.fail(
                f"{tag} Tracked file hygiene & secret scan: "
                "potential Google API key detected in tracked file(s)",
                [line for line in wt_proc.stdout.splitlines() if line],
            )
            failed = True

        idx_proc = self.run_capture(
            [git, "grep", "--cached", "-I", "-l", "-E", "--", GOOGLE_API_KEY_PATTERN],
            c_locale=True,
        )
        if idx_proc.returncode > 1:
            self.fail(
                f"{tag} Tracked file hygiene & secret scan: "
                f"git grep --cached failed (exit {idx_proc.returncode})"
            )
            failed = True
        elif idx_proc.returncode == 0 and idx_proc.stdout.strip():
            self.fail(
                f"{tag} Tracked file hygiene & secret scan: "
                "potential Google API key detected in staged file(s)",
                [line for line in idx_proc.stdout.splitlines() if line],
            )
            failed = True

        has_head = self.run_capture([git, "rev-parse", "--verify", "HEAD"]).returncode == 0
        if has_head:
            rev_range = self.resolve_commit_range(git)

            diff_proc = self.run_capture(
                [git, "log", rev_range, "-m", f"-G{GOOGLE_API_KEY_PATTERN}", "--format=%h"],
                c_locale=True,
            )
            if diff_proc.returncode != 0:
                self.fail(
                    f"{tag} Tracked file hygiene & secret scan: "
                    f"git log -G failed (exit {diff_proc.returncode})"
                )
                failed = True
            elif diff_proc.stdout.strip():
                commits = list(dict.fromkeys(line for line in diff_proc.stdout.splitlines() if line))
                self.fail(
                    f"{tag} Tracked file hygiene & secret scan: "
                    "potential Google API key detected in commit diff(s)",
                    [f"commit {sha}" for sha in commits],
                )
                failed = True

            msg_proc = self.run_capture(
                [
                    git,
                    "log",
                    rev_range,
                    "--extended-regexp",
                    f"--grep={GOOGLE_API_KEY_PATTERN}",
                    "--format=%h",
                ],
                c_locale=True,
            )
            if msg_proc.returncode != 0:
                self.fail(
                    f"{tag} Tracked file hygiene & secret scan: "
                    f"git log --grep failed (exit {msg_proc.returncode})"
                )
                failed = True
            elif msg_proc.stdout.strip():
                commits = list(dict.fromkeys(line for line in msg_proc.stdout.splitlines() if line))
                self.fail(
                    f"{tag} Tracked file hygiene & secret scan: "
                    "potential Google API key detected in commit message(s)",
                    [f"commit {sha}" for sha in commits],
                )
                failed = True

        if not failed:
            self.pass_(
                f"{tag} Tracked file hygiene & secret scan: "
                "0 forbidden files and 0 Google API key matches (tracked, staged, commits)"
            )

    def check_zero_ai_attribution(self, tag: str) -> None:
        git = self.tool("git")
        if not git:
            self.fail(f"{tag} Commit hygiene: git not found on PATH")
            return

        if self.run_capture([git, "rev-parse", "--verify", "HEAD"]).returncode != 0:
            self.pass_(f"{tag} Commit hygiene: skipped (no commits yet)")
            return

        rev_range = self.resolve_commit_range(git)
        log_proc = self.run_capture([git, "log", rev_range, "--format=%h %B"], c_locale=True)
        if log_proc.returncode != 0:
            self.fail(f"{tag} Commit hygiene: git log failed for range {rev_range}")
            return

        hits = [line for line in log_proc.stdout.splitlines() if _is_ai_attribution_line(line)]
        if hits:
            self.fail(
                f"{tag} Commit hygiene: AI attribution detected in commit messages",
                hits,
            )
        else:
            self.pass_(f"{tag} Commit hygiene: 0 AI attribution lines found")

    def check_shell_scripts(self, tag: str) -> None:
        failed = False
        required_scripts = (
            "scripts/agent_check.sh",
            "scripts/dev-install.sh",
            "plugin/scripts/run-companion.sh",
        )
        for req in required_scripts:
            if not (self.repo_root / req).is_file():
                self.fail(f"{tag} Shell syntax: missing required script {req}")
                failed = True

        search_dirs = [self.repo_root / "scripts"]
        plugin_scripts = self.repo_root / "plugin" / "scripts"
        if plugin_scripts.is_dir():
            search_dirs.append(plugin_scripts)

        scripts: list[pathlib.Path] = []
        for directory in search_dirs:
            if directory.is_dir():
                scripts.extend(sorted(p for p in directory.rglob("*.sh") if p.is_file()))

        if not scripts:
            self.fail(f"{tag} Shell syntax: no .sh files found under scripts/ or plugin/scripts/")
            failed = True

        bash_bin = self.tool("bash")
        sys_bash = pathlib.Path("/bin/bash")
        check_sys_bash = os.name != "nt" and sys_bash.is_file() and os.access(sys_bash, os.X_OK)

        if os.name != "nt" and not bash_bin:
            self.fail(f"{tag} Shell syntax: bash not found on PATH")
            failed = True

        non_exec: list[str] = []
        bad_syntax: list[str] = []
        for script in scripts:
            rel = script.relative_to(self.repo_root).as_posix()
            if not self.is_executable(script):
                non_exec.append(rel)
            if bash_bin:
                if self.run_capture([bash_bin, "-n", "--", str(script)]).returncode != 0:
                    bad_syntax.append(rel)
                    continue
            if check_sys_bash:
                if self.run_capture([str(sys_bash), "-n", "--", str(script)]).returncode != 0:
                    bad_syntax.append(rel)

        if non_exec:
            self.fail(f"{tag} Shell syntax: missing executable bit (-x) on {' '.join(non_exec)}")
            failed = True
        if bad_syntax:
            self.fail(f"{tag} Shell syntax: failed bash -n on {' '.join(bad_syntax)}")
            failed = True

        dev_install = self.repo_root / "scripts" / "dev-install.sh"
        if dev_install.is_file():
            content = dev_install.read_text(encoding="utf-8")
            if re.search(r"config\.json", content, re.IGNORECASE):
                self.fail(f"{tag} Shell syntax: scripts/dev-install.sh must not reference config.json")
                failed = True

        if not failed:
            self.pass_(
                f"{tag} Shell syntax: all {len(scripts)} scripts/*.sh and plugin/scripts/*.sh "
                "valid & executable (dev-install.sh zero config.json refs)"
            )

    def check_version_sync_and_packaging(self, tag: str) -> None:
        failed = False
        node_bin = self.tool("node")
        if not node_bin:
            self.fail(f"{tag} Version sync & packaging: node not found on PATH")
            return

        # 5a. 4-way TOML/JSON version sync + npm/PyPI manifest assertions + py_compile
        cargo_ver, manifest_errors = _validate_manifests_and_py_compile(self.repo_root)
        if manifest_errors:
            self.fail(
                f"{tag} Version sync & packaging: 4-way manifest/Python validation failed",
                manifest_errors,
            )
            failed = True

        # 5b. JS shim existence, executable bit, node --check, and execFileSync allow-list hygiene
        npm_shim = self.repo_root / "packages" / "npm" / "agy-companion" / "bin" / "agy-companion.js"
        npm_gen = self.repo_root / "packages" / "npm" / "generate-platform-pkgs.mjs"

        if not npm_shim.is_file():
            self.fail(
                f"{tag} Version sync & packaging: "
                "missing packages/npm/agy-companion/bin/agy-companion.js"
            )
            failed = True
        else:
            if not self.is_executable(npm_shim):
                self.fail(
                    f"{tag} Version sync & packaging: "
                    "packages/npm/agy-companion/bin/agy-companion.js is not executable (expected 0755)"
                )
                failed = True
            if self.run_capture([node_bin, "--check", str(npm_shim)]).returncode != 0:
                self.fail(
                    f"{tag} Version sync & packaging: node --check failed on bin/agy-companion.js"
                )
                failed = True
            shim_text = npm_shim.read_text(encoding="utf-8")
            if "execFileSync" not in shim_text:
                self.fail(
                    f"{tag} Version sync & packaging: bin/agy-companion.js must use execFileSync"
                )
                failed = True
            unsafe_hits = [
                f"{idx}:{line.strip()}"
                for idx, line in enumerate(shim_text.splitlines(), start=1)
                if UNSAFE_JS_RE.search(line)
            ]
            if unsafe_hits:
                self.fail(
                    f"{tag} Version sync & packaging: "
                    "unsafe exec/shell pattern detected in bin/agy-companion.js",
                    unsafe_hits,
                )
                failed = True

        if not npm_gen.is_file():
            self.fail(
                f"{tag} Version sync & packaging: missing packages/npm/generate-platform-pkgs.mjs"
            )
            failed = True
        else:
            if not self.is_executable(npm_gen):
                self.fail(
                    f"{tag} Version sync & packaging: "
                    "packages/npm/generate-platform-pkgs.mjs is not executable (expected 0755)"
                )
                failed = True
            if self.run_capture([node_bin, "--check", str(npm_gen)]).returncode != 0:
                self.fail(
                    f"{tag} Version sync & packaging: "
                    "node --check failed on generate-platform-pkgs.mjs"
                )
                failed = True
            elif cargo_ver:
                with tempfile.TemporaryDirectory() as tmp_out:
                    gen_proc = self.run_capture(
                        [node_bin, str(npm_gen), "--out-dir", tmp_out]
                    )
                    if gen_proc.returncode != 0:
                        self.fail(
                            f"{tag} Version sync & packaging: "
                            "generate-platform-pkgs.mjs dry-run exited non-zero",
                            [gen_proc.stderr.strip()] if gen_proc.stderr.strip() else None,
                        )
                        failed = True
                    else:
                        gen_errors = _validate_generated_platform_pkgs(
                            pathlib.Path(tmp_out), cargo_ver
                        )
                        if gen_errors:
                            self.fail(
                                f"{tag} Version sync & packaging: "
                                "generate-platform-pkgs.mjs dry-run validation failed",
                                gen_errors,
                            )
                            failed = True

        if cargo_ver:
            bump_error = self._check_pr_version_bump(cargo_ver)
            if bump_error:
                self.fail(
                    f"{tag} Version sync & packaging: PR version bump check failed",
                    [bump_error],
                )
                failed = True

        # 5c. Release packaging & npm publish helper scripts existence & executable bit
        for rel_script in ("package_release_asset.py", "npm_publish.py"):
            helper_path = self.repo_root / "scripts" / rel_script
            if not helper_path.is_file():
                self.fail(
                    f"{tag} Version sync & packaging: missing scripts/{rel_script}"
                )
                failed = True
            elif not self.is_executable(helper_path):
                self.fail(
                    f"{tag} Version sync & packaging: "
                    f"scripts/{rel_script} is not executable (expected 0755)"
                )
                failed = True

        # 5d. Registry-safe README.md links/images (no relative paths that break on PyPI/npmjs.com)
        readme_errors = _validate_readme_absolute_urls(self.repo_root / "README.md")
        if readme_errors:
            self.fail(
                f"{tag} Version sync & packaging: README.md contains relative links/images "
                "(must use absolute https:// URLs or # anchors for PyPI/npmjs.com rendering)",
                readme_errors,
            )
            failed = True

        if not failed:
            self.pass_(
                f"{tag} Version sync & packaging: 4-way version {cargo_ver}, PR version bump, publishConfig, "
                "5 platform manifests, README absolute URLs, node --check, execFileSync hygiene & py_compile passed"
            )

    def _check_pr_version_bump(self, current_ver: str) -> str | None:
        git = self.tool("git")
        if not git:
            return None

        base_ref = "origin/main"
        gh_base = os.environ.get("GITHUB_BASE_REF", "").strip()
        if gh_base:
            candidate = f"origin/{gh_base}"
            if self.run_capture([git, "rev-parse", "--verify", candidate]).returncode == 0:
                base_ref = candidate
            elif self.run_capture([git, "rev-parse", "--verify", gh_base]).returncode == 0:
                base_ref = gh_base

        if self.run_capture([git, "rev-parse", "--verify", base_ref]).returncode != 0:
            return None

        is_pr_event = os.environ.get("GITHUB_EVENT_NAME", "").strip() == "pull_request"
        if not is_pr_event:
            ahead_proc = self.run_capture([git, "rev-list", "--count", f"{base_ref}..HEAD"])
            ahead_count = int(ahead_proc.stdout.strip()) if ahead_proc.returncode == 0 and ahead_proc.stdout.strip().isdigit() else 0
            branch_proc = self.run_capture([git, "rev-parse", "--abbrev-ref", "HEAD"])
            branch = branch_proc.stdout.strip() if branch_proc.returncode == 0 else ""
            status_proc = self.run_capture([git, "status", "--porcelain"])
            is_dirty = status_proc.returncode == 0 and bool(status_proc.stdout.strip())

            # On clean main (or untouched branch with no commits ahead of origin/main), skip.
            if ahead_count == 0 and (not is_dirty or branch == "main"):
                return None

        base_cargo = self.run_capture([git, "show", f"{base_ref}:Cargo.toml"])
        if base_cargo.returncode != 0:
            return None

        try:
            base_ver = _parse_toml_value_text(base_cargo.stdout, "workspace.package", "version", f"{base_ref}:Cargo.toml")
        except Exception as exc:
            return f"failed to read base version from {base_ref}:Cargo.toml: {exc}"

        try:
            cur_parsed = versioning.parse_version(current_ver)
        except ValueError:
            return (
                f"current workspace version {current_ver!r} is not valid SemVer "
                "(expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-dev.N)"
            )
        try:
            base_parsed = versioning.parse_version(base_ver)
        except ValueError:
            return (
                f"base version {base_ver!r} on {base_ref} is not valid SemVer "
                "(expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-dev.N)"
            )

        if cur_parsed <= base_parsed:
            if cur_parsed == base_parsed and self._is_version_bump_exempt_change(git, base_ref):
                return None
            if self._is_valid_dev_track_retarget(git, base_parsed, cur_parsed):
                return None
            return (
                f"PR version bump required: workspace version {current_ver} is not greater than "
                f"{base_ref} ({base_ver}); run 'python3 -B scripts/bump_version.py' to bump the dev "
                "version (or '--release' for a release-prep PR)"
            )
        return None

    def _is_valid_dev_track_retarget(
        self,
        git: str,
        base_parsed: versioning.ParsedVersion,
        cur_parsed: versioning.ParsedVersion,
    ) -> bool:
        """Allow retargeting an unpublished -dev.N track to a different X.Y.Z
        dev track strictly newer than the latest published vX.Y.Z git tag,
        while preserving or incrementing the dev counter (dev.N or dev.(N+1)).
        """
        if not (base_parsed.is_dev and cur_parsed.is_dev):
            return False
        assert base_parsed.dev is not None and cur_parsed.dev is not None
        if cur_parsed.dev not in (base_parsed.dev, base_parsed.dev + 1):
            return False
        if (cur_parsed.major, cur_parsed.minor, cur_parsed.patch) == (
            base_parsed.major,
            base_parsed.minor,
            base_parsed.patch,
        ):
            return False

        tags_proc = self.run_capture([git, "tag", "-l", "v*"])
        if tags_proc.returncode != 0:
            return False
        latest_release: versioning.ParsedVersion | None = None
        for raw_tag in tags_proc.stdout.splitlines():
            tag = raw_tag.strip()
            if not tag.startswith("v"):
                continue
            try:
                parsed = versioning.parse_version(tag[1:])
            except ValueError:
                continue
            if parsed.is_final and (latest_release is None or parsed > latest_release):
                latest_release = parsed
        if latest_release is not None and cur_parsed <= latest_release:
            return False
        return True

    def _is_version_bump_exempt_change(self, git: str, base_ref: str) -> bool:
        """Return True iff every changed/untracked path relative to base_ref is exempt
        (docs/**, .agents/**, .github/**, or root *.md), matching .github/workflows/ci.yml.
        """
        diff_proc = self.run_capture(
            [git, "diff", "-z", "--name-only", f"{base_ref}...HEAD"],
            c_locale=True,
        )
        if diff_proc.returncode != 0:
            diff_proc = self.run_capture(
                [git, "diff", "-z", "--name-only", base_ref, "HEAD"],
                c_locale=True,
            )
            if diff_proc.returncode != 0:
                return False

        changed: set[str] = {p for p in diff_proc.stdout.split("\0") if p}

        status_proc = self.run_capture(
            [git, "status", "--porcelain=v1", "-z", "-uall"],
            c_locale=True,
        )
        if status_proc.returncode != 0:
            return False

        tokens = status_proc.stdout.split("\0")
        idx = 0
        while idx < len(tokens):
            entry = tokens[idx]
            idx += 1
            if not entry:
                continue
            if len(entry) < 4:
                return False
            xy = entry[:2]
            path = entry[3:]
            changed.add(path)
            if "R" in xy or "C" in xy:
                if idx < len(tokens) and tokens[idx]:
                    changed.add(tokens[idx])
                    idx += 1

        if not changed:
            return False

        for raw_path in changed:
            norm = raw_path.replace("\\", "/")
            if ".." in norm.split("/"):
                return False
            is_exempt = (
                norm.startswith((".github/", ".agents/", "docs/"))
                or ("/" not in norm and norm.endswith(".md"))
            )
            if not is_exempt:
                return False
        return True

    def _validate_ui_bundle_file(
        self, tag: str, bundle_path: pathlib.Path, *, expect_dev_debug: bool
    ) -> int | None:
        rel = bundle_path.relative_to(self.repo_root).as_posix()
        if not bundle_path.is_file() or bundle_path.stat().st_size == 0:
            self.fail(f"{tag} Static & UI: {rel} missing or empty")
            return None

        bundle_bytes = bundle_path.stat().st_size
        failed = False
        if bundle_bytes <= 0 or bundle_bytes >= MAX_UI_BUNDLE_BYTES:
            self.fail(
                f"{tag} Static & UI: {rel} size {bundle_bytes} bytes "
                f"must be > 0 and < {MAX_UI_BUNDLE_BYTES} bytes"
            )
            failed = True

        ext_hits = _scan_file_regex(self.repo_root, bundle_path, UI_EXTERNAL_TAG_RE)
        if ext_hits:
            self.fail(
                f"{tag} Static & UI: external resource tag(s) detected in {rel}",
                ext_hits,
            )
            failed = True

        bundle_sink_hits = _scan_file_regex(self.repo_root, bundle_path, UI_S5_SINK_RE)
        if bundle_sink_hits:
            self.fail(
                f"{tag} Static & UI: forbidden sink(s) detected in {rel}",
                bundle_sink_hits,
            )
            failed = True

        bundle_ext_fetch_hits = _scan_file_regex(
            self.repo_root, bundle_path, UI_BUNDLE_EXT_FETCH_RE
        )
        if bundle_ext_fetch_hits:
            self.fail(
                f"{tag} Static & UI: external URL fetch() detected in {rel}",
                bundle_ext_fetch_hits,
            )
            failed = True

        bundle_text = bundle_path.read_text(encoding="utf-8", errors="replace")
        debug_tokens = ("get_debug_config", "set_debug_config", "dev-debug-toggle")
        if expect_dev_debug:
            missing_tokens = [tok for tok in debug_tokens if tok not in bundle_text]
            if missing_tokens:
                self.fail(
                    f"{tag} Static & UI: {rel} missing expected dev-debug token(s)",
                    missing_tokens,
                )
                failed = True
        else:
            leaked_tokens = [tok for tok in debug_tokens if tok in bundle_text]
            if leaked_tokens:
                self.fail(
                    f"{tag} Static & UI: {rel} must exclude dev-debug token(s) in release build",
                    leaked_tokens,
                )
                failed = True

        return None if failed else bundle_bytes

    def check_fmt_ui_static_and_hermeticity(self, tag: str) -> None:
        failed = False

        # Rust formatting (OS-independent)
        if (self.repo_root / "Cargo.toml").is_file():
            cargo_bin = self.tool("cargo")
            if not cargo_bin:
                self.fail(f"{tag} Static & UI: Cargo.toml present but cargo not found on PATH")
                failed = True
            elif self.run_stream([cargo_bin, "fmt", "--all", "--", "--check"]) != 0:
                self.fail(f"{tag} Static & UI: cargo fmt --all -- --check failed")
                failed = True

        # Optional deterministic UI build check (CI repo-checks)
        if self.verify_ui_build:
            npm_bin = self.tool("npm")
            git_bin = self.tool("git")
            ui_dir = str(self.repo_root / "ui")
            if not npm_bin:
                self.fail(f"{tag} Static & UI: npm not found on PATH for --verify-ui-build")
                failed = True
            elif not git_bin:
                self.fail(f"{tag} Static & UI: git not found on PATH for --verify-ui-build")
                failed = True
            else:
                for step_cmd in (
                    [npm_bin, "--prefix", ui_dir, "ci"],
                    [npm_bin, "--prefix", ui_dir, "run", "typecheck"],
                    [npm_bin, "--prefix", ui_dir, "run", "build"],
                    [npm_bin, "--prefix", ui_dir, "run", "build", "--", "--mode", "dev-debug"],
                    [git_bin, "diff", "--exit-code", "--", "ui/dist/index.html"],
                ):
                    if self.run_stream(step_cmd) != 0:
                        self.fail(
                            f"{tag} Static & UI: --verify-ui-build step failed: "
                            f"{' '.join(step_cmd)}"
                        )
                        failed = True
                        break

        # UI static S5 sink & single-file bundle size gate
        ui_src = self.repo_root / "ui" / "src"
        ui_bundle = self.repo_root / "ui" / "dist" / "index.html"
        bundle_bytes = 0

        if not ui_src.is_dir():
            self.fail(f"{tag} Static & UI: missing ui/src directory")
            failed = True
        else:
            src_hits = _scan_dir_regex(self.repo_root, ui_src, UI_S5_SINK_RE)
            if src_hits:
                self.fail(
                    f"{tag} Static & UI: forbidden DOM/JS/network sink(s) detected in ui/src/",
                    src_hits,
                )
                failed = True

            # S5 same-origin sidecar fetch guard: fetch() is only permitted inside
            # ui/src/transport.ts and must strictly target relative /_api/ paths.
            bad_fetch_hits: list[str] = []
            for path in sorted(ui_src.rglob("*")):
                if not path.is_file():
                    continue
                rel = path.relative_to(self.repo_root).as_posix()
                text = path.read_text(encoding="utf-8", errors="replace")
                for line_no, line in enumerate(text.splitlines(), start=1):
                    if UI_FETCH_RE.search(line):
                        if path.name != "transport.ts":
                            bad_fetch_hits.append(
                                f"{rel}:{line_no}: fetch() is only allowed inside ui/src/transport.ts"
                            )
                        elif not UI_ALLOWED_SIDECAR_FETCH_RE.search(line):
                            bad_fetch_hits.append(
                                f"{rel}:{line_no}: fetch() in ui/src/transport.ts must target relative /_api/ paths only"
                            )
            if bad_fetch_hits:
                self.fail(
                    f"{tag} Static & UI: S5 fetch() policy violation in ui/src/",
                    bad_fetch_hits,
                )
                failed = True

            validated_bytes = self._validate_ui_bundle_file(
                tag, ui_bundle, expect_dev_debug=False
            )
            if validated_bytes is None:
                failed = True
            else:
                bundle_bytes = validated_bytes

            if self.verify_ui_build:
                ui_dev_bundle = self.repo_root / "ui" / "dist-dev" / "index.html"
                if self._validate_ui_bundle_file(tag, ui_dev_bundle, expect_dev_debug=True) is None:
                    failed = True

        # 5 Automated Static Hermeticity & S3/S4 Security Guards (Gate 6c)
        guard_errors = _run_static_hermeticity_guards(self.repo_root)
        if guard_errors:
            self.fail(
                f"{tag} Static & UI: static hermeticity/security guard(s) failed",
                guard_errors,
            )
            failed = True

        whats_new_errors = _validate_whats_new_manifest(self.repo_root)
        if whats_new_errors:
            self.fail(
                f"{tag} Static & UI: ui/src/whats_new.json validation failed",
                whats_new_errors,
            )
            failed = True

        if not failed:
            build_note = " (+ deterministic UI rebuild)" if self.verify_ui_build else ""
            self.pass_(
                f"{tag} Static & UI: cargo fmt, 5 static hermeticity/security guards, whats_new.json, 0 forbidden sinks/external tags, "
                f"ui/dist/index.html is {bundle_bytes} bytes (< {MAX_UI_BUNDLE_BYTES}){build_note}"
            )

    def check_plugin_bundle(self, tag: str) -> None:
        logo_validator = self.repo_root / "scripts" / "check_plugin_logo.py"
        if not logo_validator.is_file():
            self.fail(f"{tag} Plugin bundle: missing scripts/check_plugin_logo.py")
            return

        val_proc = self.run_capture(
            [sys.executable, "-B", str(logo_validator), str(self.repo_root)]
        )
        if val_proc.returncode != 0:
            details = [
                line
                for line in (val_proc.stderr + "\n" + val_proc.stdout).splitlines()
                if line.strip()
            ]
            self.fail(
                f"{tag} Plugin bundle: JSON manifest and Expat SVG logo validation failed",
                details,
            )
            return

        agy_bin = self.tool("agy")
        if not agy_bin:
            self.pass_(
                f"{tag} Plugin bundle: all 2 plugin JSON manifests and logo valid; "
                "skipped agy plugin validate --strict ./plugin (agy CLI not found on PATH)"
            )
            return

        if self.run_stream([agy_bin, "plugin", "validate", "--strict", str(self.repo_root / "plugin")]) == 0:
            self.pass_(
                f"{tag} Plugin bundle: all 2 plugin JSON manifests, logo, "
                "and agy plugin validate --strict ./plugin passed"
            )
        else:
            self.fail(f"{tag} Plugin bundle: agy plugin validate --strict ./plugin failed")

    # ------------------------------------------------------------------
    # OS-dependent runtime checks
    # ------------------------------------------------------------------

    def check_rust_clippy(self, tag: str) -> None:
        cargo_bin = self.tool("cargo")
        if not cargo_bin:
            self.fail(f"{tag} Rust clippy: cargo not found on PATH")
            return
        debug_ok = (
            self.run_stream([cargo_bin, "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"]) == 0
        )
        dev_debug_ok = (
            self.run_stream(
                [
                    cargo_bin,
                    "clippy",
                    "--workspace",
                    "--all-targets",
                    "--features",
                    "dev-debug",
                    "--",
                    "-D",
                    "warnings",
                ]
            )
            == 0
        )
        release_ok = (
            self.run_stream([cargo_bin, "clippy", "--workspace", "--lib", "--bins", "--release", "--", "-D", "warnings"])
            == 0
        )
        if debug_ok and dev_debug_ok and release_ok:
            self.pass_(
                f"{tag} Rust clippy: debug, dev-debug --all-targets, and release --lib --bins -D warnings passed"
            )
        elif not debug_ok:
            self.fail(f"{tag} Rust clippy: cargo clippy --workspace --all-targets -- -D warnings failed")
        elif not dev_debug_ok:
            self.fail(
                f"{tag} Rust clippy: cargo clippy --workspace --all-targets --features dev-debug -- -D warnings failed"
            )
        else:
            self.fail(f"{tag} Rust clippy: cargo clippy --workspace --lib --bins --release -- -D warnings failed")

    def check_rust_tests(self, tag: str) -> None:
        cargo_bin = self.tool("cargo")
        if not cargo_bin:
            self.fail(f"{tag} Rust tests: cargo not found on PATH")
            return
        if self.run_stream([cargo_bin, "test", "--workspace"]) != 0:
            self.fail(f"{tag} Rust tests: cargo test --workspace failed")
            return
        npm_bin = self.tool("npm")
        ui_dir = self.repo_root / "ui"
        if npm_bin and (ui_dir / "node_modules").is_dir():
            if (
                self.run_stream(
                    [npm_bin, "--prefix", str(ui_dir), "run", "build", "--", "--mode", "dev-debug"]
                )
                != 0
            ):
                self.fail(
                    f"{tag} Rust tests: npm --prefix ui run build -- --mode dev-debug failed"
                )
                return
        if self.run_stream([cargo_bin, "test", "--workspace", "--features", "dev-debug"]) != 0:
            self.fail(f"{tag} Rust tests: cargo test --workspace --features dev-debug failed")
            return
        self.pass_(f"{tag} Rust tests: cargo test --workspace and --features dev-debug passed")

    def check_ui_tests(self, tag: str) -> None:
        npm_bin = self.tool("npm")
        if not npm_bin:
            self.fail(f"{tag} UI tests: npm not found on PATH")
            return
        if self.run_stream([npm_bin, "--prefix", str(self.repo_root / "ui"), "test"]) != 0:
            self.fail(f"{tag} UI tests: npm --prefix ui test failed")
            return
        if (
            self.run_stream(
                [npm_bin, "--prefix", str(self.repo_root / "packages" / "npm" / "agy-companion"), "test"]
            )
            != 0
        ):
            self.fail(f"{tag} UI tests: npm --prefix packages/npm/agy-companion test failed")
            return
        self.pass_(
            f"{tag} UI tests: npm --prefix ui test and npm --prefix packages/npm/agy-companion test passed"
        )

    def check_svg_validator_unit_tests(self, tag: str) -> None:
        test_scripts = (
            self.repo_root / "scripts" / "test_check_plugin_logo.py",
            self.repo_root / "scripts" / "test_check_guards.py",
            self.repo_root / "scripts" / "test_version_bump.py",
            self.repo_root / "scripts" / "test_release_packaging.py",
            self.repo_root / "scripts" / "test_pr_screenshots.py",
            self.repo_root / "scripts" / "test_whats_new.py",
            self.repo_root / "scripts" / "test_npm_publish.py",
            self.repo_root / "scripts" / "test_dev_install.py",
            self.repo_root / "scripts" / "test_live_gate.py",
        )
        failed = False
        for test_script in test_scripts:
            rel = test_script.relative_to(self.repo_root).as_posix()
            if not test_script.is_file():
                self.fail(f"{tag} Script unit tests: missing {rel}")
                failed = True
                continue
            proc = self.run_capture([sys.executable, "-B", str(test_script)])
            if proc.returncode != 0:
                details = [
                    line for line in (proc.stdout + "\n" + proc.stderr).splitlines() if line.strip()
                ]
                self.fail(f"{tag} Script unit tests: {rel} failed", details)
                failed = True
        if not failed:
            names = ", ".join(p.relative_to(self.repo_root).as_posix() for p in test_scripts)
            self.pass_(f"{tag} Script unit tests: {names} passed")

    def check_e2e_suite(self, tag: str) -> None:
        cargo_bin = self.tool("cargo")
        if not cargo_bin:
            self.fail(f"{tag} Opaque-box E2E: cargo not found on PATH")
            return
        if self.run_stream([cargo_bin, "build", "-p", "companion-cli"]) != 0:
            self.fail(f"{tag} Opaque-box E2E: cargo build -p companion-cli failed")
            return
        bin_name = "agy-companion.exe" if os.name == "nt" else "agy-companion"
        binary_path = self.repo_root / "target" / "debug" / bin_name
        e2e_runner = self.repo_root / "e2e" / "run_e2e.py"
        cmd = [
            sys.executable,
            "-B",
            str(e2e_runner),
            "--suite",
            "all",
            "--workers",
            "4",
            "--binary",
            str(binary_path),
            "--repo-root",
            str(self.repo_root),
            "-v",
        ]
        if self.run_stream(cmd) == 0:
            self.pass_(f"{tag} Opaque-box E2E: --suite all --workers 4 passed")
        else:
            self.fail(f"{tag} Opaque-box E2E: e2e/run_e2e.py --suite all failed")

    # ------------------------------------------------------------------
    # Orchestration
    # ------------------------------------------------------------------

    def run(self, profile: str) -> int:
        started = time.monotonic()
        if profile in ("repo", "all"):
            self.check_governance_files("[repo 1/7]")
            self.check_tracked_hygiene_and_secrets("[repo 2/7]")
            self.check_zero_ai_attribution("[repo 3/7]")
            self.check_shell_scripts("[repo 4/7]")
            self.check_version_sync_and_packaging("[repo 5/7]")
            self.check_fmt_ui_static_and_hermeticity("[repo 6/7]")
            self.check_plugin_bundle("[repo 7/7]")

        if profile in ("os", "all"):
            os_total = 5 if self.with_e2e else 4
            self.check_rust_clippy(f"[os 1/{os_total}]")
            self.check_rust_tests(f"[os 2/{os_total}]")
            self.check_ui_tests(f"[os 3/{os_total}]")
            self.check_svg_validator_unit_tests(f"[os 4/{os_total}]")
            if self.with_e2e:
                self.check_e2e_suite(f"[os 5/{os_total}]")

        elapsed = time.monotonic() - started
        if self.failures > 0:
            print(
                f"\ncheck.py failed ({self.failures} failure(s), profile={profile}, {elapsed:.2f}s)",
                flush=True,
            )
            return 1
        print(
            f"\nAll check.py gates passed (profile={profile}, {elapsed:.2f}s).",
            flush=True,
        )
        return 0


def run_audit(root: pathlib.Path) -> int:
    root = root.resolve()
    today = datetime.date.today()
    stats = _collect_agents_budget_stats(root)
    always_on_bytes = int(stats["always_on_bytes"])  # type: ignore[arg-type]
    agents_md_bytes = int(stats["agents_md_bytes"])  # type: ignore[arg-type]
    always_on_rules: list[tuple[str, int]] = stats["always_on_rules"]  # type: ignore[assignment]
    skills: list[tuple[str, int, int]] = stats["skills"]  # type: ignore[assignment]
    skills_total_desc = int(stats["skills_total_desc_bytes"])  # type: ignore[arg-type]

    print("=== agy-companion Repo Audit (read-only) ===", flush=True)
    print(
        f"\n[1] always_on context budget: {always_on_bytes} B / {AGENTS_ALWAYS_ON_MAX_BYTES} B cap "
        f"(advisory {AGENTS_ALWAYS_ON_ADVISORY_BYTES} B)",
        flush=True,
    )
    print(f"    - AGENTS.md: {agents_md_bytes} B", flush=True)
    for rule_rel, rule_bytes in always_on_rules:
        print(f"    - {rule_rel}: {rule_bytes} B", flush=True)

    print(
        f"\n[2] .agents/skills/ budgets: total desc {skills_total_desc} B / {SKILL_DESC_TOTAL_MAX_BYTES} B cap "
        f"(advisory {SKILL_DESC_TOTAL_ADVISORY_BYTES} B)",
        flush=True,
    )
    for name, desc_b, file_b in skills:
        flags: list[str] = []
        if desc_b > SKILL_DESC_MAX_BYTES:
            flags.append(f"desc>{SKILL_DESC_MAX_BYTES}")
        elif desc_b > SKILL_DESC_ADVISORY_BYTES:
            flags.append(f"desc>{SKILL_DESC_ADVISORY_BYTES}")
        if file_b > SKILL_FILE_MAX_BYTES:
            flags.append(f"file>{SKILL_FILE_MAX_BYTES}")
        flag_note = f" [{', '.join(flags)}]" if flags else ""
        print(
            f"    - {name}: desc {desc_b} B (cap {SKILL_DESC_MAX_BYTES} B), "
            f"file {file_b} B (cap {SKILL_FILE_MAX_BYTES} B){flag_note}",
            flush=True,
        )

    print("\n[3] docs/ lifecycle audit:", flush=True)
    docs_dir = root / "docs"
    proposals_dir = docs_dir / "proposals"
    if proposals_dir.is_dir():
        proposal_files = sorted(proposals_dir.glob("*.md"))
        print(f"    - docs/proposals/: {len(proposal_files)} file(s)", flush=True)
        for p in proposal_files:
            fm, _ = _parse_yaml_frontmatter(p.read_text(encoding="utf-8", errors="replace"))
            status = fm.get("status", "?") if fm else "no-frontmatter"
            lv = fm.get("last_verified", "") if fm else ""
            age_note = ""
            if status == "deferred" and _is_valid_iso_date(lv):
                age_days = (today - datetime.date.fromisoformat(lv)).days
                age_note = f", deferred age={age_days}d"
            print(f"      * {p.name}: status={status}, last_verified={lv or 'none'}{age_note}", flush=True)
    else:
        print("    - docs/proposals/: not present", flush=True)

    archive_exists = (docs_dir / "archive").exists()
    todo_files = [p.relative_to(root).as_posix() for p in sorted(docs_dir.rglob("*-todo.md"))] if docs_dir.is_dir() else []
    print(f"    - docs/archive/ present: {archive_exists}; *-todo.md count: {len(todo_files)}", flush=True)

    decisions_dir = docs_dir / "decisions"
    decision_files = sorted(decisions_dir.glob("*.md")) if decisions_dir.is_dir() else []
    print(f"    - docs/decisions/: {len(decision_files)} ADR(s)", flush=True)
    for d in decision_files:
        fm, _ = _parse_yaml_frontmatter(d.read_text(encoding="utf-8", errors="replace"))
        status = fm.get("status", "missing") if fm else "no-frontmatter"
        lv = fm.get("last_verified", "none") if fm else "none"
        print(f"      * {d.name}: status={status}, last_verified={lv}", flush=True)

    docs_findings = _validate_docs_lifecycle(root)
    print(
        f"    - docs/ lifecycle & docs/README.md sync findings (ENFORCE_DOCS_LIFECYCLE={ENFORCE_DOCS_LIFECYCLE}): "
        f"{len(docs_findings)}",
        flush=True,
    )
    for finding in docs_findings[:20]:
        print(f"      * {finding}", flush=True)
    if len(docs_findings) > 20:
        print(f"      * ... ({len(docs_findings) - 20} more)", flush=True)

    table_findings = _audit_readme_table_cells(root, max_chars=120)
    print(f"\n[4] crates/*/README.md table cells > 120 chars: {len(table_findings)}", flush=True)
    for tf in table_findings:
        print(f"    - {tf}", flush=True)

    loc_rows = _collect_loc_leaderboard(root)
    top_prod = sorted(loc_rows, key=lambda r: (r[2], r[3]), reverse=True)[:15]
    top_test = sorted(loc_rows, key=lambda r: (r[3], r[2]), reverse=True)[:10]
    print("\n[5] Top files by production LOC (Rust/TS/Python):", flush=True)
    for lang, rel, prod_loc, test_loc in top_prod:
        print(f"    - [{lang}] {rel}: prod={prod_loc}, test={test_loc}", flush=True)
    print("    Top files by test LOC:", flush=True)
    for lang, rel, prod_loc, test_loc in top_test:
        print(f"    - [{lang}] {rel}: test={test_loc}, prod={prod_loc}", flush=True)

    return 0


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Unified cross-platform verification runner for agy-companion."
    )
    parser.add_argument(
        "--profile",
        choices=("repo", "os", "all"),
        default="all",
        help="Verification profile to execute (default: all).",
    )
    parser.add_argument(
        "--verify-ui-build",
        action="store_true",
        help="Rebuild ui/dist/index.html via npm ci/typecheck/build and assert zero git diff.",
    )
    parser.add_argument(
        "--with-e2e",
        action="store_true",
        help="Build companion-cli and run the parallel opaque-box E2E suite (--suite all --workers 4).",
    )
    parser.add_argument(
        "--audit",
        action="store_true",
        help="Print read-only governance, doc lifecycle, README table width, and LOC audit metrics (always exits 0).",
    )
    parser.add_argument(
        "--repo-root",
        type=pathlib.Path,
        default=pathlib.Path(__file__).resolve().parent.parent,
        help="Repository root directory (default: parent of scripts/).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.audit:
        return run_audit(args.repo_root)
    runner = CheckRunner(
        repo_root=args.repo_root,
        verify_ui_build=args.verify_ui_build,
        with_e2e=args.with_e2e,
    )
    return runner.run(args.profile)


if __name__ == "__main__":
    raise SystemExit(main())
