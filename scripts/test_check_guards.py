#!/usr/bin/env python3
"""Unit tests for scripts/check.py governance, markdown, docs lifecycle, audit, and static guards."""

from __future__ import annotations

import contextlib
import io
import pathlib
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import check  # noqa: E402


def _write_guard_baseline(root: pathlib.Path) -> None:
    """Create minimal valid repo layout satisfying Guard 4 (S4 reqwest) so Guards 1/2/3/5 can be isolated."""
    (root / "Cargo.toml").write_text(
        '[workspace]\nmembers = []\n\n[workspace.dependencies]\n'
        'reqwest = { version = "0.12", default-features = false, features = ["rustls"] }\n',
        encoding="utf-8",
    )
    (root / "crates").mkdir(parents=True, exist_ok=True)
    (root / "e2e").mkdir(parents=True, exist_ok=True)


def _write_valid_docs_tree(root: pathlib.Path) -> None:
    """Create a minimal valid docs/ tree passing _validate_docs_lifecycle."""
    docs = root / "docs"
    (docs / "design").mkdir(parents=True, exist_ok=True)
    (docs / "proposals").mkdir(parents=True, exist_ok=True)
    (docs / "decisions").mkdir(parents=True, exist_ok=True)
    (docs / "assets").mkdir(parents=True, exist_ok=True)

    (docs / "design" / "architecture.md").write_text(
        "---\nstatus: canonical\nlast_verified: 2026-12-04\n---\n# Architecture\n",
        encoding="utf-8",
    )
    (docs / "proposals" / "future.md").write_text(
        "---\nstatus: proposed\nlast_verified: 2026-12-04\n---\n# Future\n",
        encoding="utf-8",
    )
    (docs / "decisions" / "0001-choice.md").write_text(
        "---\nstatus: accepted\nlast_verified: 2026-12-04\n---\n# ADR 1\n",
        encoding="utf-8",
    )
    (docs / "assets" / "panel.png").write_bytes(b"png")
    (docs / "README.md").write_text(
        "# Docs\n\n"
        "- [Architecture](design/architecture.md)\n"
        "- [Future](proposals/future.md)\n"
        "- [ADR 1](decisions/0001-choice.md)\n"
        "- ![Panel](assets/panel.png)\n"
        "- [Repo](https://example.com)\n"
        "- [Section](#docs)\n",
        encoding="utf-8",
    )


class TestMarkdownRelativeLinks(unittest.TestCase):
    def test_valid_links_and_ignored_schemes_or_code(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "docs" / "design").mkdir(parents=True)
            (root / "docs" / "design" / "arch.md").write_text("# Arch\n", encoding="utf-8")
            (root / "AGENTS.md").write_text(
                "# Agents\n\n"
                "Valid: [Arch](docs/design/arch.md#overview)\n"
                "Angle+Query: [Arch](<docs/design/arch.md?v=1> \"Architecture\")\n"
                "Ignored schemes:\n"
                "- [HTTP](http://example.com/missing)\n"
                "- [HTTPS](https://example.com/missing)\n"
                "- [Mail](mailto:dev@example.com)\n"
                "- [Anchor](#local-heading)\n"
                "- [Sidecar](sidecar://agy-companion/proxy/)\n"
                "Inline code span: `[broken](docs/does-not-exist.md)` and ``[x](nope.md)``\n\n"
                "```markdown\n"
                "[broken in backtick fence](docs/missing.md)\n"
                "```\n\n"
                "~~~markdown\n"
                "[broken in tilde fence](docs/also-missing.md)\n"
                "~~~\n",
                encoding="utf-8",
            )
            self.assertEqual(check._validate_markdown_relative_links(root), [])

    def test_rejects_broken_absolute_and_escaping_links(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "docs").mkdir(parents=True)
            (root / "docs" / "guide.md").write_text(
                "# Guide\n\n"
                "- [Broken](missing.md)\n"
                "- [RootSlash](/AGENTS.md)\n"
                "- [Escape](../../outside.md)\n",
                encoding="utf-8",
            )
            errors = check._validate_markdown_relative_links(root)
            self.assertEqual(len(errors), 3, f"expected 3 link errors, got {errors!r}")
            self.assertTrue(any("broken relative Markdown link" in e for e in errors))
            self.assertTrue(any("must not start with '/'" in e for e in errors))
            self.assertTrue(any("escapes repository root" in e for e in errors))


class TestAgentsLayout(unittest.TestCase):
    def _write_valid_agents(self, root: pathlib.Path) -> None:
        (root / "AGENTS.md").write_text("# AGENTS\n", encoding="utf-8")
        rules = root / ".agents" / "rules"
        rules.mkdir(parents=True, exist_ok=True)
        (rules / "workflow.md").write_text(
            "---\ntrigger: always_on\n---\n# Workflow\n",
            encoding="utf-8",
        )
        (rules / "ux.md").write_text(
            "---\ntrigger: model_decision\ndescription: UX rules.\n---\n# UX\n",
            encoding="utf-8",
        )
        skill = root / ".agents" / "skills" / "local-dev"
        skill.mkdir(parents=True, exist_ok=True)
        (skill / "SKILL.md").write_text(
            "---\nname: local-dev\ndescription: Run local dev workflow.\n---\n# Local Dev\n",
            encoding="utf-8",
        )

    def test_valid_layout_passes(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._write_valid_agents(root)
            errors, advisories = check._validate_agents_layout(root, enforce_budgets=True)
            self.assertEqual(errors, [])
            self.assertEqual(advisories, [])

    def test_invalid_frontmatter_and_skill_names_fail(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._write_valid_agents(root)
            rules = root / ".agents" / "rules"
            (rules / "bad-trigger.md").write_text(
                "---\ntrigger: invalid_mode\n---\n",
                encoding="utf-8",
            )
            (rules / "missing-trigger.md").write_text(
                "---\ndescription: no trigger\n---\n",
                encoding="utf-8",
            )
            (rules / "no-desc-model-decision.md").write_text(
                "---\ntrigger: model_decision\n---\n",
                encoding="utf-8",
            )
            (rules / "no-frontmatter.md").write_text("# No frontmatter\n", encoding="utf-8")

            skills = root / ".agents" / "skills"
            bad_name = skills / "wrong-name"
            bad_name.mkdir(parents=True)
            (bad_name / "SKILL.md").write_text(
                "---\nname: other-name\ndescription: ok\n---\n",
                encoding="utf-8",
            )
            empty_desc = skills / "empty-desc"
            empty_desc.mkdir(parents=True)
            (empty_desc / "SKILL.md").write_text(
                "---\nname: empty-desc\ndescription:   \n---\n",
                encoding="utf-8",
            )
            no_skill_md = skills / "missing-file"
            no_skill_md.mkdir(parents=True)

            errors, _ = check._validate_agents_layout(root, enforce_budgets=False)
            joined = "\n".join(errors)
            self.assertIn("bad-trigger.md", joined)
            self.assertIn("missing-trigger.md", joined)
            self.assertIn("no-desc-model-decision.md", joined)
            self.assertIn("no-frontmatter.md", joined)
            self.assertIn("must match directory name", joined)
            self.assertIn("frontmatter 'description' must be non-empty", joined)
            self.assertIn("missing SKILL.md", joined)

    def test_enforce_budgets_toggles_advisory_vs_error(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._write_valid_agents(root)
            # Exceed always_on > 16_384 B
            (root / "AGENTS.md").write_text("a" * 17_000, encoding="utf-8")

            # Exceed per-skill description > 450 B and total > 2_200 B across multiple skills
            skills = root / ".agents" / "skills"
            for idx in range(5):
                sdir = skills / f"skill-{idx}"
                sdir.mkdir(parents=True)
                desc = "d" * 460
                (sdir / "SKILL.md").write_text(
                    f"---\nname: skill-{idx}\ndescription: {desc}\n---\n# Skill {idx}\n",
                    encoding="utf-8",
                )

            errs_off, adv_off = check._validate_agents_layout(root, enforce_budgets=False)
            self.assertEqual(errs_off, [])
            self.assertTrue(any("always_on prose" in a and "hard cap" in a for a in adv_off))
            self.assertTrue(any("description 460 B exceeds 450 B cap" in a for a in adv_off))
            self.assertTrue(any("total description" in a and "2200 B cap" in a for a in adv_off))

            errs_on, adv_on = check._validate_agents_layout(root, enforce_budgets=True)
            self.assertEqual(adv_on, [])
            self.assertTrue(any("always_on prose" in e and "hard cap" in e for e in errs_on))
            self.assertTrue(any("description 460 B exceeds 450 B cap" in e for e in errs_on))
            self.assertTrue(any("total description" in e and "2200 B cap" in e for e in errs_on))


class TestGuard1CfgTestSpans(unittest.TestCase):
    def test_extract_spans_and_prod_after_cfg_test_helpers_does_not_trigger_guard1(self) -> None:
        rust_src = (
            "// #[cfg(test)] fn fake_in_comment() { let port = 24141; }\n"
            "const DOC: &str = \"#[cfg(test)] fn fake_in_str() { let port = 24141; }\";\n\n"
            "#[cfg(test)]\n"
            "mod tests;\n\n"
            "#[cfg(test)]\n"
            "fn helper() {\n"
            "    let x = \"{ brace in string }\";\n"
            "}\n\n"
            "#[cfg(test)]\n"
            "pub(super) fn scoped_helper() -> u16 {\n"
            "    42\n"
            "}\n\n"
            "fn prod_between() -> u16 {\n"
            "    let port = 24141;\n"
            "    port\n"
            "}\n\n"
            "fn uses_cfg_if(cond: bool) -> u16 {\n"
            "    #[cfg(test)]\n"
            "    if cond {\n"
            "        return 1;\n"
            "    } else {\n"
            "        return 2;\n"
            "    }\n"
            "    let listen_port = 24141;\n"
            "    let p = NonZeroU16::new(24141);\n"
            "    listen_port + p.map(|v| v.get()).unwrap_or(0)\n"
            "}\n"
        )
        spans = check._extract_cfg_test_spans(rust_src)
        self.assertEqual(len(spans), 3, f"expected 3 braced #[cfg(test)] spans, got {len(spans)}")
        for _, span_text in spans:
            self.assertNotIn("24141", span_text)
            self.assertNotIn("mod tests;", span_text)

        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            _write_guard_baseline(root)
            prod_file = root / "crates" / "companion-core" / "src" / "config.rs"
            prod_file.parent.mkdir(parents=True, exist_ok=True)
            prod_file.write_text(rust_src, encoding="utf-8")

            errors = check._run_static_hermeticity_guards(root)
            guard1_errors = [e for e in errors if e.startswith("Guard 1")]
            self.assertEqual(guard1_errors, [], f"unexpected Guard 1 errors: {guard1_errors!r}")

    def test_24141_inside_cfg_test_mod_and_fn_triggers_guard1(self) -> None:
        cases = [
            (
                "cfg_test_mod",
                "#[cfg(test)]\nmod tests {\n    fn t() {\n        let port = 24141;\n    }\n}\n",
            ),
            (
                "cfg_test_fn",
                "#[cfg(test)]\nfn helper() {\n    let p = ProxyPort::new(24141);\n}\n",
            ),
            (
                "cfg_test_pub_super_fn",
                "#[cfg(test)]\npub(super) fn helper() {\n    bind(\"127.0.0.1:24141\");\n}\n",
            ),
            (
                "cfg_test_if",
                "fn f(c: bool) {\n    #[cfg(test)]\n    if c {\n        let listen_port = 24141;\n    }\n}\n",
            ),
        ]
        for label, src in cases:
            with self.subTest(case=label):
                with tempfile.TemporaryDirectory() as td:
                    root = pathlib.Path(td)
                    _write_guard_baseline(root)
                    rs_file = root / "crates" / "companion-core" / "src" / "sample.rs"
                    rs_file.parent.mkdir(parents=True, exist_ok=True)
                    rs_file.write_text(src, encoding="utf-8")

                    errors = check._run_static_hermeticity_guards(root)
                    guard1_errors = [e for e in errors if e.startswith("Guard 1")]
                    self.assertTrue(
                        guard1_errors,
                        f"expected Guard 1 failure for {label}, got {errors!r}",
                    )


class TestGuard2And3OpaqueBoxE2E(unittest.TestCase):
    def test_rejects_agents_and_other_whitebox_repo_refs_in_e2e(self) -> None:
        bad_snippets = [
            ("agents_str", 'p = ".agents/rules/workflow.md"\n'),
            ("agents_root_div", 'def f(repo_root):\n    return repo_root / ".agents" / "skills"\n'),
            ("crates_str", 'p = "crates/companion-core/src/lib.rs"\n'),
            ("docs_root_div", 'def f(self):\n    return self.repo_root / "docs" / "README.md"\n'),
            ("ui_src_str", 'p = "ui/src/main.ts"\n'),
            ("agents_md_str", 'p = "AGENTS.md"\n'),
            ("readme_md_str", 'p = "README.md"\n'),
            ("agent_check_ref", 'cmd = "./scripts/agent_check.sh"\n'),
            ("check_py_ref", 'cmd = "scripts/check.py"\n'),
        ]
        for label, body in bad_snippets:
            with self.subTest(case=label):
                with tempfile.TemporaryDirectory() as td:
                    root = pathlib.Path(td)
                    _write_guard_baseline(root)
                    (root / "e2e" / "test_sample.py").write_text(body, encoding="utf-8")
                    errors = check._run_static_hermeticity_guards(root)
                    guard2_errors = [e for e in errors if e.startswith("Guard 2")]
                    self.assertTrue(
                        guard2_errors,
                        f"expected Guard 2 failure for {label}, got {errors!r}",
                    )

    def test_rejects_run_cli_missing_or_none_env(self) -> None:
        bad_cases = [
            ("missing_env", 'def f(run_cli):\n    return run_cli(["--version"])\n'),
            ("none_env", 'def f(run_cli):\n    return run_cli(["--version"], env=None)\n'),
        ]
        for label, body in bad_cases:
            with self.subTest(case=label):
                with tempfile.TemporaryDirectory() as td:
                    root = pathlib.Path(td)
                    _write_guard_baseline(root)
                    (root / "e2e" / "test_env.py").write_text(body, encoding="utf-8")
                    errors = check._run_static_hermeticity_guards(root)
                    guard3_errors = [e for e in errors if e.startswith("Guard 3")]
                    self.assertTrue(
                        guard3_errors,
                        f"expected Guard 3 failure for {label}, got {errors!r}",
                    )

    def test_allows_opaque_box_e2e_test_with_explicit_env(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            _write_guard_baseline(root)
            (root / "e2e" / "test_opaque.py").write_text(
                'def run_it(run_cli, env):\n'
                '    return run_cli(["--version"], env=env)\n',
                encoding="utf-8",
            )
            errors = check._run_static_hermeticity_guards(root)
            self.assertEqual(errors, [])


class TestGuards4And5SecurityAndRepoBaseline(unittest.TestCase):
    def test_rejects_reqwest_compression_and_danger_accept_invalid_certs(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            _write_guard_baseline(root)
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = []\n\n[workspace.dependencies]\n'
                'reqwest = { version = "0.12", features = ["gzip"] }\n',
                encoding="utf-8",
            )
            rs_file = root / "crates" / "companion-proxy" / "src" / "client.rs"
            rs_file.parent.mkdir(parents=True, exist_ok=True)
            rs_file.write_text(
                "fn bad(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {\n"
                "    b.danger_accept_invalid_certs(true)\n"
                "}\n",
                encoding="utf-8",
            )
            errors = check._run_static_hermeticity_guards(root)
            self.assertTrue(any(e.startswith("Guard 4") and "gzip" in e for e in errors), errors)
            self.assertTrue(
                any(e.startswith("Guard 4") and "default-features = false" in e for e in errors),
                errors,
            )
            self.assertTrue(any(e.startswith("Guard 5") for e in errors), errors)

    def test_real_repo_passes_all_5_static_guards(self) -> None:
        # Note: CLI common::BIN and CompanionUiServer isolation are enforced by Rust compile-time
        # visibility rather than source-regex allow-lists.
        self.assertEqual(check._run_static_hermeticity_guards(REPO_ROOT), [])


class TestDocsLifecycle(unittest.TestCase):
    def test_valid_docs_tree_passes(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            _write_valid_docs_tree(root)
            self.assertEqual(check._validate_docs_lifecycle(root), [])

    def test_rejects_archive_todo_bad_frontmatter_and_index_drift(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            _write_valid_docs_tree(root)
            docs = root / "docs"

            (docs / "archive").mkdir()
            (docs / "design" / "leftover-todo.md").write_text(
                "---\nstatus: canonical\nlast_verified: 2026-12-04\n---\n",
                encoding="utf-8",
            )
            (docs / "design" / "bad-design.md").write_text(
                "---\nstatus: draft\nlast_verified: 2026-02-30\n---\n",
                encoding="utf-8",
            )
            (docs / "proposals" / "no-fm.md").write_text("# No frontmatter\n", encoding="utf-8")
            (docs / "proposals" / "deferred-no-date.md").write_text(
                "---\nstatus: deferred\n---\n",
                encoding="utf-8",
            )
            (docs / "decisions" / "0002-bad.md").write_text(
                "---\nstatus: canonical\nlast_verified: not-a-date\n---\n",
                encoding="utf-8",
            )
            (docs / "README.md").write_text(
                "# Docs\n\n"
                "- [Architecture](design/architecture.md)\n"
                "- [Broken](design/missing.md)\n",
                encoding="utf-8",
            )

            errors = check._validate_docs_lifecycle(root)
            joined = "\n".join(errors)
            self.assertIn("docs/archive/", joined)
            self.assertIn("*-todo.md", joined)
            self.assertIn("must be 'canonical'", joined)
            self.assertIn("2026-02-30", joined)
            self.assertIn("missing leading '---' YAML frontmatter delimiter", joined)
            self.assertIn("deferred proposal frontmatter 'last_verified'", joined)
            self.assertIn("must be 'accepted' or 'superseded'", joined)
            self.assertIn("broken link to docs/design/missing.md", joined)
            self.assertIn("missing link to docs/assets/panel.png", joined)
            self.assertIn("missing link to docs/proposals/future.md", joined)
            self.assertIn("missing link to docs/decisions/0001-choice.md", joined)


class TestCommitHygiene(unittest.TestCase):
    def test_allows_non_ai_automation_bot_coauthors_and_rejects_ai_attribution(self) -> None:
        allowed_lines = [
            "Co-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>",
            "Co-authored-by: renovate[bot] <29139614+renovate[bot]@users.noreply.github.com>",
            "Co-authored-by: github-actions[bot] <41898282+github-actions[bot]@users.noreply.github.com>",
            "Co-authored-by: Jane Doe <jane@example.com>",
        ]
        for line in allowed_lines:
            self.assertFalse(
                check._is_ai_attribution_line(line),
                f"expected non-AI line to be allowed: {line!r}",
            )

        rejected_lines = [
            "Co-authored-by: Claude <noreply@anthropic.com>",
            "Co-authored-by: Gemini <gemini@google.com>",
            "Co-authored-by: Copilot <175728472+Copilot@users.noreply.github.com>",
            "Co-authored-by: coding-bot[bot] <bot@example.com>",
            "Co-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com> generated with claude",
            "Generated with Claude Code",
        ]
        for line in rejected_lines:
            self.assertTrue(
                check._is_ai_attribution_line(line),
                f"expected AI attribution line to be rejected: {line!r}",
            )


class TestAuditMode(unittest.TestCase):
    def test_audit_mode_exits_zero_on_real_and_synthetic_repo(self) -> None:
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc_real = check.main(["--audit", "--repo-root", str(REPO_ROOT)])
        self.assertEqual(rc_real, 0)
        out = buf.getvalue()
        self.assertIn("always_on context budget", out)
        self.assertIn(".agents/skills/ budgets", out)
        self.assertIn("docs/ lifecycle audit", out)
        self.assertIn("crates/*/README.md table cells", out)
        self.assertIn("Top files by production LOC", out)

        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            _write_valid_docs_tree(root)
            buf2 = io.StringIO()
            with contextlib.redirect_stdout(buf2):
                rc_syn = check.main(["--audit", "--repo-root", str(root)])
            self.assertEqual(rc_syn, 0)


if __name__ == "__main__":
    unittest.main()
