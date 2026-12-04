#!/usr/bin/env python3
"""Unified cross-platform verification runner for agy-companion.

Profiles:
  --profile repo : OS-independent hygiene, secrets, commits, shell syntax,
                   4-way version/packaging sync, rustfmt, UI S5/bundle gate,
                   7 static hermeticity & S3/S4 guards, and plugin manifest/SVG checks.
  --profile os   : OS-dependent runtime checks (cargo clippy, cargo test,
                   UI behavioral tests, SVG validator unit tests, and optional
                   parallel opaque-box E2E via --with-e2e).
  --profile all  : Both repo and os checks (default; invoked by scripts/agent_check.sh).
"""

from __future__ import annotations

import argparse
import ast
import datetime
import io
import json
import os
import pathlib
import py_compile
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tokenize

sys.dont_write_bytecode = True

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import versioning  # noqa: E402

MAX_UI_BUNDLE_BYTES = 512_000

ENFORCE_AGENTS_BUDGETS = False
ENFORCE_DOCS_LIFECYCLE = False

AGENTS_ALWAYS_ON_ADVISORY_BYTES = 14_000
AGENTS_ALWAYS_ON_MAX_BYTES = 16_384
SKILL_DESC_ADVISORY_BYTES = 300
SKILL_DESC_MAX_BYTES = 450
SKILL_DESC_TOTAL_ADVISORY_BYTES = 1_700
SKILL_DESC_TOTAL_MAX_BYTES = 2_200
SKILL_FILE_MAX_BYTES = 16_384

FORBIDDEN_TRACKED_RE = re.compile(
    r"(^|/)\.DS_Store$"
    r"|(^|/)\.env($|\.)"
    r"|(^|/)\.antigravitycli/"
    r"|(^|/)\.remember/"
    r"|^target/"
    r"|(^|/)node_modules/"
    r"|(^|/)__pycache__/"
    r"|\.py[cod]$"
    r"|\.(pem|key)$"
)
ENV_EXAMPLE_RE = re.compile(r"(^|/)\.env\.example$")

GOOGLE_API_KEY_PATTERN = r"AIza[0-9A-Za-z_-]{35}"

AI_ATTRIBUTION_RE = re.compile(
    r"co-authored-by:.*((claude|gemini|copilot|openai|chatgpt|anthropic|antigravity|cursor)"
    r"|(^|[^A-Za-z0-9])(ai|bot)([^A-Za-z0-9]|$))"
    r"|generated with\s+((claude|gemini|copilot)|ai([^A-Za-z0-9]|$))",
    re.IGNORECASE,
)

UNSAFE_JS_RE = re.compile(
    r"""(^|[^A-Za-z0-9_$])(exec|execSync)\s*\(|shell\s*:\s*(true|['"])"""
)

UI_S5_SINK_RE = re.compile(
    r"innerHTML|outerHTML|insertAdjacentHTML|document\.write|dangerouslySetInnerHTML"
    r"|localStorage|sessionStorage|document\.cookie|new\s+Function|XMLHttpRequest"
    r"|(^|[^A-Za-z0-9_$])(eval|alert|confirm|prompt)\s*\("
)

UI_FETCH_RE = re.compile(r"(^|[^A-Za-z0-9_$])fetch\s*\(")
UI_ALLOWED_SIDECAR_FETCH_RE = re.compile(r"""fetch\(\s*[`'"]/_api/""")
UI_BUNDLE_EXT_FETCH_RE = re.compile(
    r"""(^|[^A-Za-z0-9_$])fetch\s*\(\s*[`'"]\s*(https?:|//)""",
    re.IGNORECASE,
)

UI_EXTERNAL_TAG_RE = re.compile(
    r"<script[^>]*\ssrc\s*=|<link[^>]*\shref\s*=|<img[^>]*\ssrc\s*=|<iframe|@import",
    re.IGNORECASE,
)

_RUST_TOKEN_RE = re.compile(
    r'[bc]?r(#*)"[\s\S]*?"\1'
    r"|b?'(?:\\(?:x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f_]+\}|.)|[^'\\])'"
    r'|[bc]?"(?:\\[\s\S]|[^"\\])*"'
    r"|//[^\n]*"
    r"|/\*[\s\S]*?\*/"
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

        hits = [line for line in log_proc.stdout.splitlines() if AI_ATTRIBUTION_RE.search(line)]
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

            if not ui_bundle.is_file() or ui_bundle.stat().st_size == 0:
                self.fail(f"{tag} Static & UI: ui/dist/index.html missing or empty")
                failed = True
            else:
                bundle_bytes = ui_bundle.stat().st_size
                if bundle_bytes <= 0 or bundle_bytes >= MAX_UI_BUNDLE_BYTES:
                    self.fail(
                        f"{tag} Static & UI: ui/dist/index.html size {bundle_bytes} bytes "
                        f"must be > 0 and < {MAX_UI_BUNDLE_BYTES} bytes"
                    )
                    failed = True

                ext_hits = _scan_file_regex(self.repo_root, ui_bundle, UI_EXTERNAL_TAG_RE)
                if ext_hits:
                    self.fail(
                        f"{tag} Static & UI: external resource tag(s) detected in ui/dist/index.html",
                        ext_hits,
                    )
                    failed = True

                bundle_sink_hits = _scan_file_regex(self.repo_root, ui_bundle, UI_S5_SINK_RE)
                if bundle_sink_hits:
                    self.fail(
                        f"{tag} Static & UI: forbidden sink(s) detected in ui/dist/index.html",
                        bundle_sink_hits,
                    )
                    failed = True

                bundle_ext_fetch_hits = _scan_file_regex(
                    self.repo_root, ui_bundle, UI_BUNDLE_EXT_FETCH_RE
                )
                if bundle_ext_fetch_hits:
                    self.fail(
                        f"{tag} Static & UI: external URL fetch() detected in ui/dist/index.html",
                        bundle_ext_fetch_hits,
                    )
                    failed = True

        # 7 Automated Static Hermeticity & S3/S4 Security Guards (Gate 6c)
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
                f"{tag} Static & UI: cargo fmt, 7 static hermeticity/security guards, whats_new.json, 0 forbidden sinks/external tags, "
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
        release_ok = (
            self.run_stream([cargo_bin, "clippy", "--workspace", "--lib", "--bins", "--release", "--", "-D", "warnings"])
            == 0
        )
        if debug_ok and release_ok:
            self.pass_(f"{tag} Rust clippy: debug --all-targets and release --lib --bins -D warnings passed")
        elif not debug_ok:
            self.fail(f"{tag} Rust clippy: cargo clippy --workspace --all-targets -- -D warnings failed")
        else:
            self.fail(f"{tag} Rust clippy: cargo clippy --workspace --lib --bins --release -- -D warnings failed")

    def check_rust_tests(self, tag: str) -> None:
        cargo_bin = self.tool("cargo")
        if not cargo_bin:
            self.fail(f"{tag} Rust tests: cargo not found on PATH")
            return
        if self.run_stream([cargo_bin, "test", "--workspace"]) == 0:
            self.pass_(f"{tag} Rust tests: cargo test --workspace passed")
        else:
            self.fail(f"{tag} Rust tests: cargo test --workspace failed")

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


# ----------------------------------------------------------------------
# Pure helper functions
# ----------------------------------------------------------------------


def _parse_toml_value(path: pathlib.Path, section: str, key: str) -> str:
    return _parse_toml_value_text(path.read_text(encoding="utf-8"), section, key, str(path))


def _parse_toml_value_text(text: str, section: str, key: str, label: str) -> str:
    try:
        import tomllib  # type: ignore[import-not-found]

        data = tomllib.loads(text)
        node: object = data
        for part in section.split("."):
            if not isinstance(node, dict) or part not in node:
                raise KeyError(f"missing [{section}]")
            node = node[part]
        if not isinstance(node, dict) or key not in node:
            raise KeyError(f"missing [{section}].{key}")
        val = node[key]
        if not isinstance(val, str) or not val:
            raise ValueError(f"[{section}].{key} must be a non-empty string")
        return val
    except ImportError:
        in_sec = False
        sec_re = re.compile(r"^\s*\[" + re.escape(section) + r"\]\s*(?:#.*)?$")
        any_sec_re = re.compile(r"^\s*\[")
        key_re = re.compile(r"^\s*" + re.escape(key) + r'\s*=\s*"([^"]+)"\s*(?:#.*)?$')
        for line in text.splitlines():
            if sec_re.match(line):
                in_sec = True
                continue
            if any_sec_re.match(line):
                in_sec = False
                continue
            if in_sec:
                m = key_re.match(line)
                if m:
                    return m.group(1)
        raise ValueError(f"could not locate [{section}].{key} in {label}")


_WHATS_NEW_MINOR_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
_WHATS_NEW_COMPARE_PREFIX = "https://github.com/Jacksunwei/agy-companion/"


def _validate_whats_new_manifest(root: pathlib.Path) -> list[str]:
    errors: list[str] = []
    manifest_path = root / "ui" / "src" / "whats_new.json"
    if not manifest_path.is_file():
        return ["missing ui/src/whats_new.json"]

    try:
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return [f"ui/src/whats_new.json must be valid UTF-8 JSON: {exc}"]

    if not isinstance(data, list):
        return ["ui/src/whats_new.json root must be a JSON array"]

    seen_minors: set[str] = set()
    for idx, entry in enumerate(data):
        ctx = f"ui/src/whats_new.json[{idx}]"
        if not isinstance(entry, dict):
            errors.append(f"{ctx} must be an object")
            continue

        minor = entry.get("minor")
        if not isinstance(minor, str) or not _WHATS_NEW_MINOR_RE.match(minor):
            errors.append(f"{ctx}.minor must match X.Y (got {minor!r})")
        elif minor in seen_minors:
            errors.append(f"{ctx}.minor {minor!r} is duplicated")
        else:
            seen_minors.add(minor)

        prev_label = entry.get("prevLabel")
        if not isinstance(prev_label, str) or not prev_label.strip():
            errors.append(f"{ctx}.prevLabel must be a non-empty string")

        compare_url = entry.get("compareUrl")
        if (
            not isinstance(compare_url, str)
            or not compare_url.startswith(_WHATS_NEW_COMPARE_PREFIX)
            or len(compare_url) <= len(_WHATS_NEW_COMPARE_PREFIX)
            or any(ch.isspace() for ch in compare_url)
        ):
            errors.append(
                f"{ctx}.compareUrl must start with {_WHATS_NEW_COMPARE_PREFIX!r} without whitespace"
            )

        highlights = entry.get("highlights")
        if not isinstance(highlights, list) or not (1 <= len(highlights) <= 5):
            errors.append(f"{ctx}.highlights must be a list of 1..=5 items")
            continue

        for h_idx, item in enumerate(highlights):
            h_ctx = f"{ctx}.highlights[{h_idx}]"
            if not isinstance(item, dict):
                errors.append(f"{h_ctx} must be an object")
                continue
            kind = item.get("kind")
            if kind not in ("new", "improved"):
                errors.append(f"{h_ctx}.kind must be 'new' or 'improved' (got {kind!r})")
            title = item.get("title")
            if not isinstance(title, str) or not title.strip():
                errors.append(f"{h_ctx}.title must be a non-empty string")
            detail = item.get("detail")
            if not isinstance(detail, str) or not detail.strip():
                errors.append(f"{h_ctx}.detail must be a non-empty string")

    cargo_toml = root / "Cargo.toml"
    if not cargo_toml.is_file():
        errors.append("missing Cargo.toml for ui/src/whats_new.json release validation")
    else:
        try:
            cargo_ver = _parse_toml_value(cargo_toml, "workspace.package", "version")
            parsed = versioning.parse_version(cargo_ver)
        except Exception as exc:
            errors.append(f"failed to parse Cargo.toml [workspace.package].version: {exc}")
        else:
            if parsed.is_final:
                cur_minor = f"{parsed.major}.{parsed.minor}"
                if cur_minor not in seen_minors:
                    errors.append(
                        f"ui/src/whats_new.json missing required entry for final release minor "
                        f"{cur_minor!r} (Cargo.toml version={cargo_ver})"
                    )

    return errors


def _validate_manifests_and_py_compile(root: pathlib.Path) -> tuple[str | None, list[str]]:
    errors: list[str] = []
    cargo_toml = root / "Cargo.toml"
    plugin_json = root / "plugin" / "plugin.json"
    npm_pkg_json = root / "packages" / "npm" / "agy-companion" / "package.json"
    pyproject_toml = root / "packages" / "python" / "pyproject.toml"
    py_src_root = root / "packages" / "python" / "python"

    for required in (cargo_toml, plugin_json, npm_pkg_json, pyproject_toml):
        if not required.is_file():
            errors.append(f"missing required manifest: {required.relative_to(root).as_posix()}")

    if errors:
        return None, errors

    try:
        cargo_ver = _parse_toml_value(cargo_toml, "workspace.package", "version")
        plugin_data = json.loads(plugin_json.read_text(encoding="utf-8"))
        plugin_ver = plugin_data.get("version")
        npm_data = json.loads(npm_pkg_json.read_text(encoding="utf-8"))
        npm_ver = npm_data.get("version")
        py_ver = _parse_toml_value(pyproject_toml, "project", "version")
        py_requires_python = _parse_toml_value(pyproject_toml, "project", "requires-python")
        py_readme = _parse_toml_value(pyproject_toml, "project", "readme")
        maturin_bindings = _parse_toml_value(pyproject_toml, "tool.maturin", "bindings")
        maturin_manifest = _parse_toml_value(pyproject_toml, "tool.maturin", "manifest-path")
        maturin_module = _parse_toml_value(pyproject_toml, "tool.maturin", "module-name")
    except Exception as exc:
        return None, [str(exc)]

    if not (cargo_ver == plugin_ver == npm_ver == py_ver):
        errors.append(
            f"4-way version mismatch: Cargo.toml={cargo_ver!r}, "
            f"plugin/plugin.json={plugin_ver!r}, "
            f"packages/npm/agy-companion/package.json={npm_ver!r}, "
            f"packages/python/pyproject.toml={py_ver!r}"
        )

    try:
        versioning.parse_version(cargo_ver)
    except ValueError as exc:
        errors.append(f"Cargo.toml [workspace.package].version {exc}")

    expected_publish = {"registry": "https://registry.npmjs.org/", "access": "public"}
    if npm_data.get("publishConfig") != expected_publish:
        errors.append(
            f"packages/npm/agy-companion/package.json publishConfig must be {expected_publish!r}, "
            f"got {npm_data.get('publishConfig')!r}"
        )

    expected_bin = {
        "agy-companion": "bin/agy-companion.js",
        "agyc": "bin/agy-companion.js",
    }
    if npm_data.get("bin") != expected_bin:
        errors.append(
            f"packages/npm/agy-companion/package.json bin must be {expected_bin!r}, "
            f"got {npm_data.get('bin')!r}"
        )

    expected_targets = {
        "@agy-companion/darwin-arm64",
        "@agy-companion/darwin-x64",
        "@agy-companion/linux-x64",
        "@agy-companion/linux-arm64",
        "@agy-companion/win32-x64",
    }
    opt_deps = npm_data.get("optionalDependencies")
    if not isinstance(opt_deps, dict):
        errors.append("packages/npm/agy-companion/package.json missing optionalDependencies object")
    else:
        missing_targets = sorted(expected_targets - set(opt_deps.keys()))
        if missing_targets:
            errors.append(f"optionalDependencies missing targets: {missing_targets}")
        for dep_name, dep_ver in sorted(opt_deps.items()):
            if dep_name.startswith("@agy-companion/") and dep_ver != cargo_ver:
                errors.append(f"optionalDependencies[{dep_name!r}]={dep_ver!r} != {cargo_ver!r}")

    if py_requires_python != ">=3.11":
        errors.append(
            f"[project].requires-python must be '>=3.11', got {py_requires_python!r}"
        )

    if py_readme != "../../README.md":
        errors.append(
            f"[project].readme must be '../../README.md', got {py_readme!r}"
        )
    else:
        resolved_readme = (pyproject_toml.parent / py_readme).resolve()
        if not resolved_readme.is_file():
            errors.append(f"[project].readme target does not exist: {py_readme}")

    if maturin_bindings != "bin":
        errors.append(f"[tool.maturin].bindings must be 'bin', got {maturin_bindings!r}")

    if maturin_module != "agy_companion":
        errors.append(
            f"[tool.maturin].module-name must be 'agy_companion', got {maturin_module!r}"
        )

    resolved_manifest = (pyproject_toml.parent / maturin_manifest).resolve()
    if not resolved_manifest.is_file():
        errors.append(f"[tool.maturin].manifest-path does not exist: {maturin_manifest}")

    py_init = py_src_root / "agy_companion" / "__init__.py"
    if not py_init.is_file():
        errors.append("missing packages/python/python/agy_companion/__init__.py")
    else:
        py_files = sorted(py_src_root.rglob("*.py"))
        e2e_runner = root / "e2e" / "run_e2e.py"
        if e2e_runner.is_file():
            py_files.extend(sorted((root / "e2e").glob("*.py")))
        scripts_dir = root / "scripts"
        if scripts_dir.is_dir():
            py_files.extend(sorted(scripts_dir.glob("*.py")))
        with tempfile.TemporaryDirectory() as td:
            for idx, py_file in enumerate(py_files):
                try:
                    py_compile.compile(
                        str(py_file),
                        cfile=os.path.join(td, f"mod_{idx}.pyc"),
                        doraise=True,
                    )
                except py_compile.PyCompileError as exc:
                    errors.append(f"py_compile failed for {py_file.relative_to(root).as_posix()}: {exc}")

    return cargo_ver, errors


def _validate_generated_platform_pkgs(out_dir: pathlib.Path, expected_ver: str) -> list[str]:
    expected_publish = {"registry": "https://registry.npmjs.org/", "access": "public"}
    targets = {
        "darwin-arm64": (["darwin"], ["arm64"]),
        "darwin-x64": (["darwin"], ["x64"]),
        "linux-x64": (["linux"], ["x64"]),
        "linux-arm64": (["linux"], ["arm64"]),
        "win32-x64": (["win32"], ["x64"]),
    }
    errors: list[str] = []
    for target, (exp_os, exp_cpu) in targets.items():
        manifest_path = out_dir / target / "package.json"
        if not manifest_path.is_file():
            errors.append(f"missing generated manifest: {target}/package.json")
            continue
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
        if data.get("name") != f"@agy-companion/{target}":
            errors.append(f"{target}: unexpected name {data.get('name')!r}")
        if data.get("version") != expected_ver:
            errors.append(f"{target}: version {data.get('version')!r} != {expected_ver!r}")
        if data.get("publishConfig") != expected_publish:
            errors.append(f"{target}: unexpected publishConfig {data.get('publishConfig')!r}")
        if data.get("os") != exp_os or data.get("cpu") != exp_cpu:
            errors.append(f"{target}: unexpected os/cpu {data.get('os')!r}/{data.get('cpu')!r}")
        if data.get("files") != ["bin/"]:
            errors.append(f"{target}: unexpected files {data.get('files')!r}")
        if data.get("preferUnplugged") is not True:
            errors.append(f"{target}: preferUnplugged must be true")
        if "exports" in data:
            errors.append(f"{target}: must omit 'exports' field")
        repo_dir = (
            data.get("repository", {}).get("directory")
            if isinstance(data.get("repository"), dict)
            else None
        )
        if repo_dir != "packages/npm":
            errors.append(f"{target}: repository.directory must be 'packages/npm', got {repo_dir!r}")
        readme_path = out_dir / target / "README.md"
        if not readme_path.is_file() or not readme_path.read_text(encoding="utf-8").strip():
            errors.append(f"{target}: missing or empty generated README.md")
    return errors


_INLINE_CODE_RE = re.compile(r"(`+)(?:(?!\1).)*?\1")
_ISO_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_CFG_TEST_ATTR_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
_VALID_RULE_TRIGGERS = frozenset({"always_on", "model_decision", "manual", "glob"})


def _unescape_yaml_double_quoted(raw: str) -> str:
    out: list[str] = []
    i = 0
    while i < len(raw):
        ch = raw[i]
        if ch == "\\" and i + 1 < len(raw):
            nxt = raw[i + 1]
            escapes = {"n": "\n", "t": "\t", "r": "\r", "\\": "\\", '"': '"'}
            out.append(escapes.get(nxt, nxt))
            i += 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def _parse_yaml_frontmatter(text: str) -> tuple[dict[str, str] | None, str | None]:
    norm = text.replace("\r\n", "\n")
    if not norm.startswith("---\n"):
        return None, "missing leading '---' YAML frontmatter delimiter"
    lines = norm.split("\n")
    end_idx: int | None = None
    for idx in range(1, len(lines)):
        if lines[idx].strip() == "---":
            end_idx = idx
            break
    if end_idx is None:
        return None, "missing closing '---' YAML frontmatter delimiter"

    data: dict[str, str] = {}
    fm_lines = lines[1:end_idx]
    i = 0
    current_key: str | None = None
    while i < len(fm_lines):
        line = fm_lines[i]
        i += 1
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if line[0].isspace():
            if current_key is None:
                return None, f"unexpected indented line in YAML frontmatter: {line!r}"
            data[current_key] = f"{data[current_key]} {stripped}".strip()
            continue

        m = re.match(r"^([A-Za-z0-9_-]+):(?:\s*(.*))?$", line)
        if not m:
            return None, f"invalid YAML frontmatter line: {line!r}"
        key = m.group(1)
        if key in data:
            return None, f"duplicate YAML frontmatter key {key!r}"
        raw_val = (m.group(2) or "").strip()
        current_key = key

        if raw_val in ("|", "|-", ">", ">-"):
            block_lines: list[str] = []
            while i < len(fm_lines):
                nxt = fm_lines[i]
                if not nxt.strip():
                    block_lines.append("")
                    i += 1
                elif nxt[0].isspace():
                    block_lines.append(nxt)
                    i += 1
                else:
                    break
            non_empty_indents = [
                len(bl) - len(bl.lstrip(" \t")) for bl in block_lines if bl.strip()
            ]
            min_indent = min(non_empty_indents) if non_empty_indents else 0
            dedented = [bl[min_indent:] if len(bl) >= min_indent else "" for bl in block_lines]
            while dedented and not dedented[-1].strip():
                dedented.pop()
            if raw_val.startswith(">"):
                paragraphs: list[str] = []
                buf: list[str] = []
                for bl in dedented:
                    if not bl.strip():
                        if buf:
                            paragraphs.append(" ".join(buf))
                            buf = []
                    else:
                        buf.append(bl.strip())
                if buf:
                    paragraphs.append(" ".join(buf))
                data[key] = "\n".join(paragraphs)
            else:
                data[key] = "\n".join(dedented)
            current_key = None
        elif len(raw_val) >= 2 and raw_val[0] == '"' and raw_val[-1] == '"':
            data[key] = _unescape_yaml_double_quoted(raw_val[1:-1])
            current_key = None
        elif len(raw_val) >= 2 and raw_val[0] == "'" and raw_val[-1] == "'":
            data[key] = raw_val[1:-1].replace("''", "'")
            current_key = None
        else:
            data[key] = raw_val

    return data, None


def _collect_agents_budget_stats(root: pathlib.Path) -> dict[str, object]:
    agents_md = root / "AGENTS.md"
    agents_md_bytes = agents_md.stat().st_size if agents_md.is_file() else 0
    always_on_rules: list[tuple[str, int]] = []

    rules_dir = root / ".agents" / "rules"
    if rules_dir.is_dir():
        for rule_path in sorted(rules_dir.glob("*.md")):
            fm, _ = _parse_yaml_frontmatter(rule_path.read_text(encoding="utf-8", errors="replace"))
            if fm is not None and fm.get("trigger", "").strip() == "always_on":
                always_on_rules.append(
                    (rule_path.relative_to(root).as_posix(), rule_path.stat().st_size)
                )

    always_on_bytes = agents_md_bytes + sum(size for _, size in always_on_rules)

    skills: list[tuple[str, int, int]] = []
    skills_dir = root / ".agents" / "skills"
    if skills_dir.is_dir():
        for skill_dir in sorted(p for p in skills_dir.iterdir() if p.is_dir()):
            skill_md = skill_dir / "SKILL.md"
            if not skill_md.is_file():
                continue
            file_bytes = skill_md.stat().st_size
            fm, _ = _parse_yaml_frontmatter(skill_md.read_text(encoding="utf-8", errors="replace"))
            desc = fm.get("description", "").strip() if fm is not None else ""
            desc_bytes = len(desc.encode("utf-8"))
            skills.append((skill_dir.name, desc_bytes, file_bytes))

    return {
        "agents_md_bytes": agents_md_bytes,
        "always_on_rules": always_on_rules,
        "always_on_bytes": always_on_bytes,
        "skills": skills,
        "skills_total_desc_bytes": sum(item[1] for item in skills),
    }


def _validate_agents_layout(
    root: pathlib.Path, *, enforce_budgets: bool = ENFORCE_AGENTS_BUDGETS
) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    advisories: list[str] = []

    agents_dir = root / ".agents"
    if not agents_dir.is_dir():
        return ["missing .agents/ directory"], advisories

    rules_dir = agents_dir / "rules"
    if rules_dir.is_dir():
        for rule_path in sorted(rules_dir.glob("*.md")):
            rel = rule_path.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(
                rule_path.read_text(encoding="utf-8", errors="replace")
            )
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            trigger = fm.get("trigger", "").strip()
            if trigger not in _VALID_RULE_TRIGGERS:
                errors.append(
                    f"{rel}: frontmatter 'trigger' must be one of {sorted(_VALID_RULE_TRIGGERS)}, got {trigger!r}"
                )
            elif trigger == "model_decision" and not fm.get("description", "").strip():
                errors.append(
                    f"{rel}: frontmatter 'description' is required when trigger == 'model_decision'"
                )

    skills_dir = agents_dir / "skills"
    if skills_dir.is_dir():
        for skill_dir in sorted(p for p in skills_dir.iterdir() if p.is_dir()):
            skill_md = skill_dir / "SKILL.md"
            if not skill_md.is_file():
                errors.append(f".agents/skills/{skill_dir.name}: missing SKILL.md")
                continue
            rel = skill_md.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(
                skill_md.read_text(encoding="utf-8", errors="replace")
            )
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            name = fm.get("name", "").strip()
            if name != skill_dir.name:
                errors.append(
                    f"{rel}: frontmatter 'name' ({name!r}) must match directory name ({skill_dir.name!r})"
                )
            if not fm.get("description", "").strip():
                errors.append(f"{rel}: frontmatter 'description' must be non-empty")

    stats = _collect_agents_budget_stats(root)
    always_on_bytes = int(stats["always_on_bytes"])  # type: ignore[arg-type]
    if always_on_bytes > AGENTS_ALWAYS_ON_MAX_BYTES:
        msg = (
            f".agents/ always_on prose {always_on_bytes} B exceeds "
            f"{AGENTS_ALWAYS_ON_MAX_BYTES} B hard cap"
        )
        (errors if enforce_budgets else advisories).append(msg)
    elif always_on_bytes > AGENTS_ALWAYS_ON_ADVISORY_BYTES:
        advisories.append(
            f".agents/ always_on prose {always_on_bytes} B exceeds "
            f"{AGENTS_ALWAYS_ON_ADVISORY_BYTES} B advisory target (cap {AGENTS_ALWAYS_ON_MAX_BYTES} B)"
        )

    skills_stats: list[tuple[str, int, int]] = stats["skills"]  # type: ignore[assignment]
    for skill_name, desc_bytes, file_bytes in skills_stats:
        if desc_bytes > SKILL_DESC_MAX_BYTES:
            msg = (
                f".agents/skills/{skill_name}/SKILL.md: description {desc_bytes} B exceeds "
                f"{SKILL_DESC_MAX_BYTES} B cap"
            )
            (errors if enforce_budgets else advisories).append(msg)
        elif desc_bytes > SKILL_DESC_ADVISORY_BYTES:
            advisories.append(
                f".agents/skills/{skill_name}/SKILL.md: description {desc_bytes} B exceeds "
                f"{SKILL_DESC_ADVISORY_BYTES} B advisory target (cap {SKILL_DESC_MAX_BYTES} B)"
            )
        if file_bytes > SKILL_FILE_MAX_BYTES:
            msg = (
                f".agents/skills/{skill_name}/SKILL.md: file size {file_bytes} B exceeds "
                f"{SKILL_FILE_MAX_BYTES} B cap"
            )
            (errors if enforce_budgets else advisories).append(msg)

    total_desc_bytes = int(stats["skills_total_desc_bytes"])  # type: ignore[arg-type]
    if total_desc_bytes > SKILL_DESC_TOTAL_MAX_BYTES:
        msg = (
            f".agents/skills/ total description {total_desc_bytes} B exceeds "
            f"{SKILL_DESC_TOTAL_MAX_BYTES} B cap"
        )
        (errors if enforce_budgets else advisories).append(msg)
    elif total_desc_bytes > SKILL_DESC_TOTAL_ADVISORY_BYTES:
        advisories.append(
            f".agents/skills/ total description {total_desc_bytes} B exceeds "
            f"{SKILL_DESC_TOTAL_ADVISORY_BYTES} B advisory target (cap {SKILL_DESC_TOTAL_MAX_BYTES} B)"
        )

    return errors, advisories


def _iter_markdown_links(text: str) -> list[tuple[int, str]]:
    """Return (1-based line_no, link_target) tuples, skipping fenced code blocks and inline code spans."""
    results: list[tuple[int, str]] = []
    in_fence = False
    fence_char = ""
    fence_len = 0
    for line_no, line in enumerate(text.splitlines(), start=1):
        stripped = line.lstrip()
        if not in_fence:
            fence_open = re.match(r"^(`{3,}|~{3,})", stripped)
            if fence_open:
                in_fence = True
                fence_char = fence_open.group(1)[0]
                fence_len = len(fence_open.group(1))
                continue
        else:
            fence_close = re.match(r"^(`{3,}|~{3,})\s*$", stripped)
            if (
                fence_close
                and fence_close.group(1)[0] == fence_char
                and len(fence_close.group(1)) >= fence_len
            ):
                in_fence = False
            continue

        cleaned = _INLINE_CODE_RE.sub(" ", line)
        for match in _README_MD_LINK_RE.finditer(cleaned):
            results.append((line_no, match.group(1).strip()))
    return results


def _validate_markdown_relative_links(root: pathlib.Path) -> list[str]:
    root_resolved = root.resolve()
    candidates: list[pathlib.Path] = []
    for single in ("AGENTS.md", "CONTRIBUTING.md", "SECURITY.md", "e2e/README.md"):
        p = root / single
        if p.is_file():
            candidates.append(p)
    for base_rel, glob_pat in (
        (".agents", "*.md"),
        ("docs", "*.md"),
        ("crates", "README.md"),
        ("plugin", "*.md"),
    ):
        base_dir = root / base_rel
        if base_dir.is_dir():
            candidates.extend(sorted(p for p in base_dir.rglob(glob_pat) if p.is_file()))

    seen: set[pathlib.Path] = set()
    md_files: list[pathlib.Path] = []
    for p in candidates:
        rp = p.resolve()
        if rp not in seen:
            seen.add(rp)
            md_files.append(p)
    md_files.sort(key=lambda p: p.relative_to(root).as_posix())

    errors: list[str] = []
    for md_path in md_files:
        rel = md_path.relative_to(root).as_posix()
        text = md_path.read_text(encoding="utf-8", errors="replace")
        for line_no, raw_target in _iter_markdown_links(text):
            lower = raw_target.lower()
            if lower.startswith(("http://", "https://", "mailto:", "sidecar://")) or raw_target.startswith("#"):
                continue
            target = raw_target.split("#", 1)[0].split("?", 1)[0]
            if not target:
                continue
            if target.startswith("/"):
                errors.append(
                    f"{rel}:{line_no}: relative Markdown link {raw_target!r} must not start with '/'"
                )
                continue
            resolved = (md_path.parent / target).resolve()
            try:
                resolved.relative_to(root_resolved)
            except ValueError:
                errors.append(
                    f"{rel}:{line_no}: relative Markdown link {raw_target!r} escapes repository root"
                )
                continue
            if not resolved.exists():
                errors.append(
                    f"{rel}:{line_no}: broken relative Markdown link {raw_target!r} "
                    f"(resolved to {resolved.relative_to(root_resolved).as_posix()})"
                )
    return errors


def _is_valid_iso_date(value: str) -> bool:
    if not _ISO_DATE_RE.match(value):
        return False
    try:
        datetime.date.fromisoformat(value)
    except ValueError:
        return False
    return True


def _validate_docs_lifecycle(root: pathlib.Path) -> list[str]:
    errors: list[str] = []
    docs_dir = root / "docs"
    if not docs_dir.is_dir():
        return ["missing docs/ directory"]

    docs_resolved = docs_dir.resolve()
    if (docs_dir / "archive").exists():
        errors.append("docs/archive/ directory is banned (close superseded work into git/GH issues)")

    for todo_file in sorted(docs_dir.rglob("*-todo.md")):
        if todo_file.is_file():
            errors.append(
                f"{todo_file.relative_to(root).as_posix()}: '*-todo.md' docs are banned "
                "(track work items in GitHub Issues)"
            )

    design_dir = docs_dir / "design"
    if design_dir.is_dir():
        for md in sorted(design_dir.glob("*.md")):
            rel = md.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            if fm.get("status", "").strip() != "canonical":
                errors.append(
                    f"{rel}: docs/design/*.md frontmatter 'status' must be 'canonical', "
                    f"got {fm.get('status', '')!r}"
                )
            lv = fm.get("last_verified", "").strip()
            if not _is_valid_iso_date(lv):
                errors.append(
                    f"{rel}: docs/design/*.md frontmatter 'last_verified' must be YYYY-MM-DD, got {lv!r}"
                )

    proposals_dir = docs_dir / "proposals"
    if proposals_dir.is_dir():
        for md in sorted(proposals_dir.glob("*.md")):
            rel = md.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            status = fm.get("status", "").strip()
            if status not in ("proposed", "deferred"):
                errors.append(
                    f"{rel}: docs/proposals/*.md frontmatter 'status' must be 'proposed' or 'deferred', "
                    f"got {status!r}"
                )
            lv = fm.get("last_verified", "").strip()
            if status == "deferred" and not _is_valid_iso_date(lv):
                errors.append(
                    f"{rel}: deferred proposal frontmatter 'last_verified' must be YYYY-MM-DD, got {lv!r}"
                )
            elif lv and not _is_valid_iso_date(lv):
                errors.append(
                    f"{rel}: proposal frontmatter 'last_verified' must be YYYY-MM-DD when present, got {lv!r}"
                )

    decisions_dir = docs_dir / "decisions"
    if decisions_dir.is_dir():
        for md in sorted(decisions_dir.glob("*.md")):
            rel = md.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            status = fm.get("status", "").strip()
            if status not in ("accepted", "superseded"):
                errors.append(
                    f"{rel}: docs/decisions/*.md frontmatter 'status' must be 'accepted' or 'superseded', "
                    f"got {status!r}"
                )
            lv = fm.get("last_verified", "").strip()
            if not _is_valid_iso_date(lv):
                errors.append(
                    f"{rel}: docs/decisions/*.md frontmatter 'last_verified' must be YYYY-MM-DD, got {lv!r}"
                )

    docs_readme = docs_dir / "README.md"
    if not docs_readme.is_file():
        errors.append("missing docs/README.md")
    else:
        linked_docs: set[str] = set()
        readme_text = docs_readme.read_text(encoding="utf-8", errors="replace")
        for line_no, raw_target in _iter_markdown_links(readme_text):
            lower = raw_target.lower()
            if lower.startswith(("http://", "https://", "mailto:", "sidecar://")) or raw_target.startswith("#"):
                continue
            target = raw_target.split("#", 1)[0].split("?", 1)[0]
            if not target:
                continue
            if target.startswith("/"):
                errors.append(f"docs/README.md:{line_no}: relative link {raw_target!r} must not start with '/'")
                continue
            resolved = (docs_dir / target).resolve()
            try:
                rel_under_docs = resolved.relative_to(docs_resolved).as_posix()
            except ValueError:
                continue
            linked_docs.add(rel_under_docs)
            if not resolved.exists():
                errors.append(f"docs/README.md:{line_no}: broken link to docs/{rel_under_docs}")

        for subdir in ("design", "proposals", "decisions", "assets"):
            sub_path = docs_dir / subdir
            if not sub_path.is_dir():
                continue
            for item in sorted(sub_path.rglob("*")):
                if not item.is_file():
                    continue
                rel_under_docs = item.relative_to(docs_dir).as_posix()
                if rel_under_docs not in linked_docs:
                    errors.append(f"docs/README.md: missing link to docs/{rel_under_docs}")

    return errors


_README_HTML_ATTR_RE = re.compile(r"""\b(?:src|href)\s*=\s*(?:"([^"]+)"|'([^']+)')""", re.IGNORECASE)
_README_MD_LINK_RE = re.compile(r"""!?\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+["'][^"']*["'])?\s*\)""")


def _validate_readme_absolute_urls(readme_path: pathlib.Path) -> list[str]:
    if not readme_path.is_file():
        return [f"missing {readme_path.name}"]

    errors: list[str] = []
    in_fence = False
    for idx, line in enumerate(readme_path.read_text(encoding="utf-8").splitlines(), start=1):
        stripped = line.lstrip()
        if stripped.startswith("```"):
            in_fence = not in_fence
            continue
        if in_fence:
            continue

        for match in _README_HTML_ATTR_RE.finditer(line):
            url = (match.group(1) or match.group(2) or "").strip()
            if url and not url.startswith(("https://", "http://", "#", "mailto:")):
                errors.append(f"README.md:{idx}: relative HTML src/href {url!r}")

        for match in _README_MD_LINK_RE.finditer(line):
            url = match.group(1).strip()
            if url and not url.startswith(("https://", "http://", "#", "mailto:")):
                errors.append(f"README.md:{idx}: relative Markdown link {url!r}")

    return errors


def _snippet(line: str, match: re.Match[str], radius: int = 80) -> str:
    start = max(0, match.start() - radius)
    end = min(len(line), match.end() + radius)
    text = line[start:end].strip()
    if start > 0:
        text = "..." + text
    if end < len(line):
        text = text + "..."
    return text


def _scan_file_regex(
    root: pathlib.Path, path: pathlib.Path, pattern: re.Pattern[str]
) -> list[str]:
    hits: list[str] = []
    rel = path.relative_to(root).as_posix()
    text = path.read_text(encoding="utf-8", errors="replace")
    for idx, line in enumerate(text.splitlines(), start=1):
        m = pattern.search(line)
        if m:
            hits.append(f"{rel}:{idx}: {_snippet(line, m)}")
    return hits


def _scan_dir_regex(
    root: pathlib.Path, directory: pathlib.Path, pattern: re.Pattern[str]
) -> list[str]:
    hits: list[str] = []
    for path in sorted(directory.rglob("*")):
        if not path.is_file():
            continue
        hits.extend(_scan_file_regex(root, path, pattern))
    return hits


def _strip_rust_comments(text: str) -> str:
    def _repl(match: re.Match[str]) -> str:
        tok = match.group(0)
        if tok.startswith("//"):
            return ""
        if tok.startswith("/*"):
            return "\n" * tok.count("\n")
        return tok

    return _RUST_TOKEN_RE.sub(_repl, text)


def _mask_rust_strings_and_comments(text: str) -> str:
    """Replace comments and string/char literals with spaces while preserving offsets and newlines."""
    return _RUST_TOKEN_RE.sub(
        lambda m: "".join("\n" if ch == "\n" else " " for ch in m.group(0)),
        text,
    )


def _extract_cfg_test_spans(raw_text: str) -> list[tuple[int, str]]:
    """Extract (start_offset, raw_slice) spans for braced items/blocks gated by #[cfg(test)].

    Ignores #[cfg(test)] inside comments/strings, skips ;-terminated declarations
    (e.g. #[cfg(test)] mod tests;) and non-braced fields/enum variants/match arms
    terminated by ',' or ';', and returns balanced { ... } spans (including any
    trailing else / else if blocks).
    """
    masked = _mask_rust_strings_and_comments(raw_text)
    spans: list[tuple[int, str]] = []
    n = len(masked)
    pos = 0

    while pos < n:
        match = _CFG_TEST_ATTR_RE.search(masked, pos)
        if match is None:
            break

        attr_start = match.start()
        i = match.end()
        paren_depth = 0
        bracket_depth = 0
        span_end: int | None = None

        while i < n:
            ch = masked[i]
            if ch == "(":
                paren_depth += 1
                i += 1
            elif ch == ")":
                paren_depth = max(0, paren_depth - 1)
                i += 1
            elif ch == "[":
                bracket_depth += 1
                i += 1
            elif ch == "]":
                bracket_depth = max(0, bracket_depth - 1)
                i += 1
            elif paren_depth == 0 and bracket_depth == 0:
                if ch in (";", ",", "}"):
                    pos = i + 1
                    span_end = None
                    break
                if ch == "{":
                    brace_depth = 1
                    j = i + 1
                    while j < n and brace_depth > 0:
                        if masked[j] == "{":
                            brace_depth += 1
                        elif masked[j] == "}":
                            brace_depth -= 1
                        j += 1
                    span_end = j
                    k = j
                    while k < n and masked[k].isspace():
                        k += 1
                    if masked.startswith("else", k) and (
                        k + 4 >= n or not (masked[k + 4].isalnum() or masked[k + 4] == "_")
                    ):
                        i = k + 4
                        continue
                    break
                i += 1
            else:
                i += 1

        if span_end is not None:
            spans.append((attr_start, raw_text[attr_start:span_end]))
            pos = span_end
        elif i >= n:
            break

    return spans


def _strip_py_comments(text: str) -> str:
    lines = text.splitlines(keepends=True)
    try:
        tokens = list(tokenize.generate_tokens(io.StringIO(text).readline))
    except tokenize.TokenError:
        return text
    comment_tokens = [tok for tok in tokens if tok.type == tokenize.COMMENT]
    for tok in reversed(comment_tokens):
        row = tok.start[0] - 1
        lines[row] = lines[row][: tok.start[1]] + lines[row][tok.end[1] :]
    return "".join(lines)


def _extract_repo_root_segments(node: ast.AST) -> list[str] | None:
    if isinstance(node, ast.Name) and node.id == "repo_root":
        return []
    if isinstance(node, ast.Attribute) and node.attr == "repo_root":
        return []
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
        base = _extract_repo_root_segments(node.left)
        if base is not None:
            if isinstance(node.right, ast.Constant) and isinstance(node.right.value, str):
                return base + [p for p in node.right.value.split("/") if p]
            return base
    if isinstance(node, ast.Call):
        if isinstance(node.func, ast.Attribute) and node.func.attr == "joinpath":
            base = _extract_repo_root_segments(node.func.value)
            if base is not None:
                segs = list(base)
                for arg in node.args:
                    if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                        segs.extend(p for p in arg.value.split("/") if p)
                return segs
        if (
            (isinstance(node.func, ast.Attribute) and node.func.attr == "join")
            or (isinstance(node.func, ast.Name) and node.func.id == "Path")
        ) and node.args:
            base = _extract_repo_root_segments(node.args[0])
            if base is not None:
                segs = list(base)
                for arg in node.args[1:]:
                    if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                        segs.extend(p for p in arg.value.split("/") if p)
                return segs
    return None


def _run_static_hermeticity_guards(root: pathlib.Path) -> list[str]:
    errors: list[str] = []

    # Guard 1: Zero raw Command::new(BIN) / tokio::process::Command::new(BIN) or
    # CARGO_BIN_EXE_agy-companion in crates/companion-cli/tests/**/*.rs outside tests/common/mod.rs.
    cli_tests_dir = root / "crates" / "companion-cli" / "tests"
    common_mod = cli_tests_dir / "common" / "mod.rs"
    raw_bin_re = re.compile(
        r"\b(?:tokio::process::|std::process::)?Command::new\s*\(\s*(?:[\w:]+::)?BIN\b"
        r"|\bCARGO_BIN_EXE_agy-companion\b"
    )
    if not cli_tests_dir.is_dir():
        errors.append("Guard 1: missing crates/companion-cli/tests directory")
    else:
        for rs_file in sorted(cli_tests_dir.rglob("*.rs")):
            if rs_file == common_mod:
                continue
            cleaned = _strip_rust_comments(rs_file.read_text(encoding="utf-8"))
            for match in raw_bin_re.finditer(cleaned):
                line_no = cleaned.count("\n", 0, match.start()) + 1
                rel = rs_file.relative_to(root).as_posix()
                errors.append(
                    f"Guard 1 ({rel}:{line_no}): "
                    "raw Command::new(BIN) or CARGO_BIN_EXE_agy-companion outside tests/common/mod.rs"
                )

    # Guard 2: Zero bare CompanionUiServer::new( or unisolated CompanionUiServer::with_options(
    # in crates/companion-ui/src/tests.rs outside isolated_ui_server_with and
    # ui_resource_reads_process_env_var_dynamically.
    ui_tests = root / "crates" / "companion-ui" / "src" / "tests.rs"
    if not ui_tests.is_file():
        errors.append("Guard 2: missing crates/companion-ui/src/tests.rs")
    else:
        cleaned = _strip_rust_comments(ui_tests.read_text(encoding="utf-8"))
        fn_re = re.compile(
            r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\b"
        )
        ctor_re = re.compile(r"\bCompanionUiServer\s*::\s*(new|with_options)\s*\(")
        fn_matches = list(fn_re.finditer(cleaned))
        fn_names = {m.group(1) for m in fn_matches}
        if "isolated_ui_server_with" not in fn_names:
            errors.append(
                "Guard 2: isolated_ui_server_with helper not found in companion-ui/src/tests.rs"
            )

        slices: list[tuple[str, int, str]] = []
        if fn_matches:
            slices.append(("<module>", 0, cleaned[: fn_matches[0].start()]))
            for idx, m in enumerate(fn_matches):
                end = fn_matches[idx + 1].start() if idx + 1 < len(fn_matches) else len(cleaned)
                slices.append((m.group(1), m.start(), cleaned[m.start() : end]))
        else:
            slices.append(("<module>", 0, cleaned))

        for fn_name, offset, body in slices:
            for match in ctor_re.finditer(body):
                ctor = match.group(1)
                allowed = (
                    (ctor == "with_options" and fn_name == "isolated_ui_server_with")
                    or (ctor == "new" and fn_name == "ui_resource_reads_process_env_var_dynamically")
                )
                if not allowed:
                    line_no = cleaned.count("\n", 0, offset + match.start()) + 1
                    errors.append(
                        f"Guard 2 (crates/companion-ui/src/tests.rs:{line_no} in {fn_name}): "
                        f"disallowed CompanionUiServer::{ctor}("
                    )

    # Guard 3: Zero direct 24141 binds or live port literals in crates/ tests or e2e/.
    rust_port_patterns = (
        re.compile(r"\bbind\s*\([^;{}]{0,200}24141\b"),
        re.compile(r"(?<![:\w])(?:listen_)?port\s*=\s*24141\b"),
        re.compile(r"\b(?:NonZeroU16::new|ProxyPort::new)\s*\(\s*24141\s*\)"),
    )
    crates_dir = root / "crates"
    for rs_file in sorted(crates_dir.rglob("*.rs")):
        rel = rs_file.relative_to(root)
        raw_text = rs_file.read_text(encoding="utf-8")
        is_test_file = "tests" in rel.parts or rs_file.name == "tests.rs"
        if is_test_file:
            spans = [(0, _strip_rust_comments(raw_text))]
        else:
            raw_spans = _extract_cfg_test_spans(raw_text)
            if not raw_spans:
                continue
            spans = [(offset, _strip_rust_comments(span_raw)) for offset, span_raw in raw_spans]
        for test_offset, test_text in spans:
            for pat in rust_port_patterns:
                for match in pat.finditer(test_text):
                    line_no = (
                        raw_text.count("\n", 0, test_offset)
                        + test_text.count("\n", 0, match.start())
                        + 1
                    )
                    errors.append(
                        f"Guard 3 ({rel.as_posix()}:{line_no}): "
                        "direct 24141 bind/port literal in Rust test"
                    )

    py_port_patterns = (
        re.compile(r"\bbind\s*\([^;\n]{0,200}24141\b"),
        re.compile(r"\b(?:listen_)?port\s*=\s*24141\b"),
        re.compile(r"""["'][^"']*:24141\b"""),
    )
    e2e_dir = root / "e2e"
    if e2e_dir.is_dir():
        for py_file in sorted(e2e_dir.rglob("*.py")):
            if "__pycache__" in py_file.parts:
                continue
            rel = py_file.relative_to(root).as_posix()
            cleaned = _strip_py_comments(py_file.read_text(encoding="utf-8"))
            for pat in py_port_patterns:
                for match in pat.finditer(cleaned):
                    line_no = cleaned.count("\n", 0, match.start()) + 1
                    errors.append(
                        f"Guard 3 ({rel}:{line_no}): direct 24141 bind/port literal in e2e"
                    )

    # Guard 4 & Guard 5: e2e opaque-box hygiene & explicit non-None env= on run_cli().
    forbidden_repo_substr = re.compile(
        r"(?:^|/)(?:crates|docs|\.agents|ui/src)(?:/|$)|(?:^|/)(?:README\.md|AGENTS\.md)$"
    )
    forbidden_repo_segments = frozenset({"crates", "docs", ".agents", "README.md", "AGENTS.md"})
    forbidden_gate_refs = ("agent_check.sh", "scripts/check.py")

    if e2e_dir.is_dir():
        for py_file in sorted(e2e_dir.rglob("*.py")):
            if "__pycache__" in py_file.parts:
                continue
            rel = py_file.relative_to(root).as_posix()
            src = py_file.read_text(encoding="utf-8")
            tree = ast.parse(src, filename=rel)
            cleaned = _strip_py_comments(src)
            for gate_ref in forbidden_gate_refs:
                if gate_ref in cleaned:
                    errors.append(f"Guard 4 ({rel}): forbidden {gate_ref} reference in e2e")
            for node in ast.walk(tree):
                if isinstance(node, ast.Constant) and isinstance(node.value, str):
                    for gate_ref in forbidden_gate_refs:
                        if gate_ref in node.value:
                            errors.append(
                                f"Guard 4 ({rel}:{node.lineno}): forbidden {gate_ref} string in e2e"
                            )

            if not py_file.name.startswith("test_"):
                continue

            for node in ast.walk(tree):
                if isinstance(node, ast.Constant) and isinstance(node.value, str):
                    if forbidden_repo_substr.search(node.value):
                        errors.append(
                            f"Guard 4 ({rel}:{node.lineno}): white-box repo path string {node.value!r}"
                        )
                segs = _extract_repo_root_segments(node)
                if segs:
                    if segs[0] in forbidden_repo_segments or segs[:2] == ["ui", "src"]:
                        errors.append(
                            f"Guard 4 ({rel}:{getattr(node, 'lineno', 0)}): "
                            f"white-box repo_root read {'/'.join(segs)!r}"
                        )
                if isinstance(node, ast.Call):
                    is_run_cli = (
                        (isinstance(node.func, ast.Name) and node.func.id == "run_cli")
                        or (isinstance(node.func, ast.Attribute) and node.func.attr == "run_cli")
                    )
                    if is_run_cli:
                        env_kw = next((kw for kw in node.keywords if kw.arg == "env"), None)
                        if env_kw is None:
                            errors.append(
                                f"Guard 5 ({rel}:{node.lineno}): run_cli() missing explicit env= keyword"
                            )
                        elif isinstance(env_kw.value, ast.Constant) and env_kw.value.value is None:
                            errors.append(
                                f"Guard 5 ({rel}:{node.lineno}): run_cli() passed env=None"
                            )

    # Guard 6 (S4): reqwest must keep default-features = false and enable zero compression features
    # (gzip, brotli, deflate, zstd) across root Cargo.toml and all crates/*/Cargo.toml.
    forbidden_reqwest_features = frozenset({"gzip", "brotli", "deflate", "zstd"})
    cargo_manifests = [root / "Cargo.toml", *sorted(crates_dir.glob("*/Cargo.toml"))]
    saw_workspace_reqwest = False
    for manifest in cargo_manifests:
        if not manifest.is_file():
            continue
        rel = manifest.relative_to(root).as_posix()
        text = manifest.read_text(encoding="utf-8")
        try:
            import tomllib  # type: ignore[import-not-found]

            data = tomllib.loads(text)
        except ImportError:
            # Minimal fallback for Python <3.11 without tomllib.
            for line_no, line in enumerate(text.splitlines(), start=1):
                stripped = line.split("#", 1)[0]
                if not re.match(r"^\s*reqwest\s*=", stripped):
                    continue
                if manifest == root / "Cargo.toml":
                    saw_workspace_reqwest = True
                for feat in sorted(forbidden_reqwest_features):
                    if re.search(rf"""["']{feat}["']""", stripped, re.IGNORECASE):
                        errors.append(
                            f"Guard 6 ({rel}:{line_no}): forbidden reqwest compression feature {feat!r}"
                        )
                if "workspace" not in stripped and not re.search(
                    r"default[-_]features\s*=\s*false\b", stripped
                ):
                    errors.append(
                        f"Guard 6 ({rel}:{line_no}): reqwest must set default-features = false"
                    )
            continue
        except Exception as exc:
            errors.append(f"Guard 6 ({rel}): failed to parse TOML: {exc}")
            continue

        dep_tables: list[tuple[str, object]] = []
        ws_node = data.get("workspace")
        if isinstance(ws_node, dict) and isinstance(ws_node.get("dependencies"), dict):
            dep_tables.append(("workspace.dependencies", ws_node["dependencies"]))
        for sec in ("dependencies", "dev-dependencies", "build-dependencies"):
            if isinstance(data.get(sec), dict):
                dep_tables.append((sec, data[sec]))
        target_node = data.get("target")
        if isinstance(target_node, dict):
            for tgt_name, tgt_val in target_node.items():
                if not isinstance(tgt_val, dict):
                    continue
                for sec in ("dependencies", "dev-dependencies", "build-dependencies"):
                    if isinstance(tgt_val.get(sec), dict):
                        dep_tables.append((f"target.{tgt_name}.{sec}", tgt_val[sec]))

        for sec_name, deps in dep_tables:
            assert isinstance(deps, dict)
            for dep_key, spec in deps.items():
                is_reqwest = dep_key == "reqwest" or (
                    isinstance(spec, dict) and spec.get("package") == "reqwest"
                )
                if not is_reqwest:
                    continue
                if manifest == root / "Cargo.toml" and sec_name == "workspace.dependencies":
                    saw_workspace_reqwest = True
                if isinstance(spec, str):
                    errors.append(
                        f"Guard 6 ({rel} [{sec_name}].{dep_key}): "
                        "reqwest must use table syntax with default-features = false"
                    )
                    continue
                if not isinstance(spec, dict):
                    errors.append(
                        f"Guard 6 ({rel} [{sec_name}].{dep_key}): unsupported reqwest dependency entry"
                    )
                    continue

                features = spec.get("features") or []
                if isinstance(features, list):
                    for feat in features:
                        if isinstance(feat, str) and feat.strip().lower() in forbidden_reqwest_features:
                            errors.append(
                                f"Guard 6 ({rel} [{sec_name}].{dep_key}): "
                                f"forbidden reqwest compression feature {feat!r} (S4)"
                            )

                df = spec.get("default-features", spec.get("default_features"))
                if spec.get("workspace") is True:
                    if df is True:
                        errors.append(
                            f"Guard 6 ({rel} [{sec_name}].{dep_key}): "
                            "reqwest workspace dependency must not set default-features = true (S4)"
                        )
                elif df is not False:
                    errors.append(
                        f"Guard 6 ({rel} [{sec_name}].{dep_key}): "
                        "reqwest must explicitly set default-features = false (S4)"
                    )

    if not saw_workspace_reqwest:
        errors.append(
            "Guard 6 (Cargo.toml): expected reqwest in [workspace.dependencies] with default-features = false"
        )

    # Guard 7 (S3): Zero danger_accept_invalid_certs anywhere in crates/**/*.rs (comment-stripped).
    danger_certs_re = re.compile(r"\bdanger_accept_invalid_certs\b")
    for rs_file in sorted(crates_dir.rglob("*.rs")):
        rel = rs_file.relative_to(root).as_posix()
        cleaned = _strip_rust_comments(rs_file.read_text(encoding="utf-8"))
        for match in danger_certs_re.finditer(cleaned):
            line_no = cleaned.count("\n", 0, match.start()) + 1
            errors.append(
                f"Guard 7 ({rel}:{line_no}): forbidden danger_accept_invalid_certs in Rust workspace (S3)"
            )

    return errors


def _audit_readme_table_cells(root: pathlib.Path, max_chars: int = 120) -> list[str]:
    findings: list[str] = []
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return findings
    for readme in sorted(crates_dir.glob("*/README.md")):
        rel = readme.relative_to(root).as_posix()
        for line_no, line in enumerate(readme.read_text(encoding="utf-8", errors="replace").splitlines(), 1):
            stripped = line.strip()
            if not stripped.startswith("|"):
                continue
            raw_cells = stripped.strip("|").split("|")
            if all(re.fullmatch(r":?-{3,}:?", c.strip()) or not c.strip() for c in raw_cells):
                continue
            for col_idx, cell in enumerate(raw_cells, start=1):
                cell_text = cell.strip()
                if len(cell_text) > max_chars:
                    findings.append(f"{rel}:{line_no} col {col_idx}: {len(cell_text)} chars (> {max_chars})")
    return findings


def _collect_loc_leaderboard(root: pathlib.Path) -> list[tuple[str, str, int, int]]:
    rows: list[tuple[str, str, int, int]] = []

    crates_dir = root / "crates"
    if crates_dir.is_dir():
        for rs_file in sorted(crates_dir.rglob("*.rs")):
            rel = rs_file.relative_to(root)
            text = rs_file.read_text(encoding="utf-8", errors="replace")
            total_loc = len(text.splitlines())
            is_test_file = "tests" in rel.parts or rs_file.name == "tests.rs"
            if is_test_file:
                prod_loc, test_loc = 0, total_loc
            else:
                spans = _extract_cfg_test_spans(text)
                test_loc = min(total_loc, sum(span.count("\n") + 1 for _, span in spans))
                prod_loc = total_loc - test_loc
            rows.append(("rust", rel.as_posix(), prod_loc, test_loc))

    for ui_dir_rel, is_test in (("ui/src", False), ("ui/tests", True)):
        ui_dir = root / ui_dir_rel
        if ui_dir.is_dir():
            for ts_file in sorted(ui_dir.rglob("*.ts")):
                rel = ts_file.relative_to(root).as_posix()
                loc = len(ts_file.read_text(encoding="utf-8", errors="replace").splitlines())
                rows.append(("ts", rel, 0 if is_test else loc, loc if is_test else 0))

    for py_dir_rel in ("scripts", "e2e"):
        py_dir = root / py_dir_rel
        if py_dir.is_dir():
            for py_file in sorted(py_dir.glob("*.py")):
                rel = py_file.relative_to(root).as_posix()
                loc = len(py_file.read_text(encoding="utf-8", errors="replace").splitlines())
                is_test = py_file.name.startswith("test_")
                rows.append(("py", rel, 0 if is_test else loc, loc if is_test else 0))

    return rows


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
