#!/usr/bin/env python3
"""Black-box acceptance and edge-case tests for .github/scripts/inject_web_analytics.py."""

from __future__ import annotations

import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
INJECTOR_SCRIPT = SCRIPT_DIR / "inject_web_analytics.py"
DOCS_SITE_DIR = REPO_ROOT / "docs" / "site"

BEACON_SRC = "https://static.cloudflareinsights.com/beacon.min.js"
EXPECTED_SITE_HTML_FILES = (
    "index.html",
    "zh-CN/index.html",
    "guides/add-custom-models.html",
    "zh-CN/guides/add-custom-models.html",
    "guides/chatgpt-codex.html",
    "guides/ollama-cloud.html",
    "guides/opencode-go.html",
    "guides/openrouter-zdr.html",
    "guides/usage-and-cost-tracking.html",
)
VALID_TOKEN = "0123456789abcdef0123456789abcdef"
BEACON_SCRIPT_RE = re.compile(
    r'<script\s+defer\s+src="https://static\.cloudflareinsights\.com/beacon\.min\.js"\s+'
    r"data-cf-beacon='([^']*)'></script>"
)


def _snapshot_tree(root: pathlib.Path) -> dict[str, bytes]:
    snapshot: dict[str, bytes] = {}
    for dirpath, _, filenames in os.walk(root, followlinks=False):
        for name in filenames:
            path = pathlib.Path(dirpath) / name
            if path.is_symlink():
                continue
            rel = path.relative_to(root).as_posix()
            snapshot[rel] = path.read_bytes()
    return snapshot


def _run_injector(
    site_dir: pathlib.Path | str,
    token: str | None,
) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    if token is None:
        env.pop("CLOUDFLARE_WEB_ANALYTICS_TOKEN", None)
    else:
        env["CLOUDFLARE_WEB_ANALYTICS_TOKEN"] = token
    return subprocess.run(
        [sys.executable, "-B", str(INJECTOR_SCRIPT), str(site_dir)],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


class TestInjectWebAnalytics(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp_path = pathlib.Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _copy_docs_site(self, name: str = "site") -> pathlib.Path:
        dest = self.tmp_path / name
        shutil.copytree(DOCS_SITE_DIR, dest, symlinks=False)
        return dest

    def test_unset_empty_or_whitespace_token_is_noop(self) -> None:
        cases: list[tuple[str, str | None]] = [
            ("unset", None),
            ("empty", ""),
            ("whitespace_only", "   \n\t  "),
        ]
        for label, token in cases:
            with self.subTest(case=label):
                site_dir = self._copy_docs_site(f"site_{label}")
                before = _snapshot_tree(site_dir)

                proc = _run_injector(site_dir, token)

                self.assertEqual(proc.returncode, 0, msg=proc.stderr)
                self.assertIn("skipping beacon injection", proc.stdout.lower())
                self.assertEqual(_snapshot_tree(site_dir), before)
                for rel, raw in before.items():
                    if rel.endswith(".html"):
                        self.assertNotIn(BEACON_SRC.encode("utf-8"), raw)

    def test_invalid_tokens_fail_closed_without_echoing_or_modifying(self) -> None:
        invalid_tokens: list[tuple[str, str]] = [
            ("too_short_7", "abcdef1"),
            ("too_long_129", "a" * 129),
            ("single_quote", "validprefix'inject"),
            ("double_quote", 'validprefix"inject'),
            ("angle_bracket_lt", "validprefix<script"),
            ("angle_bracket_gt", "validprefix>script"),
            ("internal_space", "valid prefix123"),
            ("internal_newline", "valid\nprefix123"),
            ("shell_semicolon", "validprefix;rm"),
            ("shell_dollar", "validprefix$HOME"),
            ("shell_backtick", "validprefix`id`"),
            ("shell_ampersand", "validprefix&echo"),
        ]
        for label, bad_token in invalid_tokens:
            with self.subTest(case=label):
                site_dir = self._copy_docs_site(f"site_bad_{label}")
                before = _snapshot_tree(site_dir)

                proc = _run_injector(site_dir, bad_token)

                self.assertNotEqual(proc.returncode, 0)
                self.assertTrue(proc.stderr.strip(), "expected diagnostic on stderr")
                self.assertNotIn("Traceback", proc.stderr)
                self.assertNotIn("can't open file", proc.stderr)
                self.assertNotIn(bad_token, proc.stdout)
                self.assertNotIn(bad_token, proc.stderr)
                self.assertEqual(_snapshot_tree(site_dir), before)

    def test_valid_token_injects_all_docs_site_html_files(self) -> None:
        cases: list[tuple[str, str, str]] = [
            ("standard_hex", VALID_TOKEN, VALID_TOKEN),
            ("padded_whitespace", f"  {VALID_TOKEN}\n", VALID_TOKEN),
            ("min_length_8_alnum_dash_underscore", "a1_b2-c3", "a1_b2-c3"),
            ("max_length_128", "x" * 128, "x" * 128),
        ]
        for label, raw_token, expected_token in cases:
            with self.subTest(case=label):
                site_dir = self._copy_docs_site(f"site_valid_{label}")
                before = _snapshot_tree(site_dir)

                proc = _run_injector(site_dir, raw_token)

                self.assertEqual(proc.returncode, 0, msg=proc.stderr)
                self.assertIn(str(len(EXPECTED_SITE_HTML_FILES)), proc.stdout)
                self.assertNotIn(expected_token, proc.stdout)
                self.assertNotIn(expected_token, proc.stderr)

                after = _snapshot_tree(site_dir)
                self.assertEqual(set(after.keys()), set(before.keys()))

                expected_json = json.dumps(
                    {"token": expected_token, "spa": False},
                    separators=(",", ":"),
                )
                expected_snippet = (
                    f'<script defer src="{BEACON_SRC}" '
                    f"data-cf-beacon='{expected_json}'></script>"
                )

                for rel in EXPECTED_SITE_HTML_FILES:
                    self.assertIn(rel, after)
                    html = after[rel].decode("utf-8")
                    matches = BEACON_SCRIPT_RE.findall(html)
                    self.assertEqual(len(matches), 1, msg=f"{rel}: {matches}")
                    self.assertEqual(
                        json.loads(matches[0]),
                        {"token": expected_token, "spa": False},
                    )
                    self.assertIn(expected_snippet, html)
                    self.assertRegex(
                        html,
                        re.compile(
                            r"(?:^|\n)[ \t]*"
                            + re.escape(expected_snippet)
                            + r"[ \t]*\n[ \t]*</body>",
                            re.IGNORECASE,
                        ),
                    )

                for rel, raw_before in before.items():
                    if not rel.endswith(".html"):
                        self.assertEqual(after[rel], raw_before, msg=rel)
                google_rel = "google4d97eeec31df1a90.html"
                self.assertIn(google_rel, after)
                self.assertEqual(after[google_rel], before[google_rel])

    def test_injection_is_idempotent_across_repeated_runs(self) -> None:
        site_dir = self._copy_docs_site("site_idempotent")

        first = _run_injector(site_dir, VALID_TOKEN)
        self.assertEqual(first.returncode, 0, msg=first.stderr)
        after_first = _snapshot_tree(site_dir)

        second = _run_injector(site_dir, VALID_TOKEN)
        self.assertEqual(second.returncode, 0, msg=second.stderr)
        after_second = _snapshot_tree(site_dir)

        self.assertEqual(after_second, after_first)
        self.assertNotIn(VALID_TOKEN, second.stdout)
        self.assertNotIn(VALID_TOKEN, second.stderr)
        for rel in EXPECTED_SITE_HTML_FILES:
            html = after_second[rel].decode("utf-8")
            self.assertEqual(len(BEACON_SCRIPT_RE.findall(html)), 1, msg=rel)

    def test_injects_before_last_closing_body_tag_case_insensitive(self) -> None:
        cases: list[tuple[str, str, str]] = [
            (
                "literal_body_in_inline_script_lowercase",
                (
                    "<!doctype html><html><body>\n"
                    "<script>const s = '</body>';</script>\n"
                    "<main>hello</main>\n"
                    "</body>\n</html>\n"
                ),
                "</body>",
            ),
            (
                "literal_body_in_inline_script_uppercase_closing",
                (
                    "<!doctype html><BODY>\n"
                    "<script>const s = '</body>';</script>\n"
                    "<main>hello</main>\n"
                    "</BODY>\n</HTML>\n"
                ),
                "</BODY>",
            ),
        ]
        for label, content, closing_tag in cases:
            with self.subTest(case=label):
                site_dir = self.tmp_path / f"site_{label}"
                site_dir.mkdir()
                target = site_dir / "index.html"
                target.write_text(content, encoding="utf-8")

                proc = _run_injector(site_dir, VALID_TOKEN)
                self.assertEqual(proc.returncode, 0, msg=proc.stderr)

                updated = target.read_text(encoding="utf-8")
                self.assertEqual(len(BEACON_SCRIPT_RE.findall(updated)), 1)
                self.assertIn("const s = '</body>';", updated)

                expected_snippet = (
                    f'<script defer src="{BEACON_SRC}" '
                    f'data-cf-beacon=\'{{"token":"{VALID_TOKEN}","spa":false}}\'></script>'
                )
                first_body_idx = updated.index("const s = '</body>';")
                beacon_idx = updated.index(expected_snippet)
                last_body_idx = updated.rfind(closing_tag)
                self.assertLess(first_body_idx, beacon_idx)
                self.assertLess(beacon_idx, last_body_idx)
                self.assertEqual(
                    updated[beacon_idx + len(expected_snippet) : last_body_idx].strip(),
                    "",
                )

    def test_missing_or_non_directory_site_dir_fails_closed(self) -> None:
        missing_dir = self.tmp_path / "does_not_exist"
        proc_missing = _run_injector(missing_dir, VALID_TOKEN)
        self.assertNotEqual(proc_missing.returncode, 0)
        self.assertTrue(proc_missing.stderr.strip())
        self.assertNotIn("Traceback", proc_missing.stderr)
        self.assertNotIn("can't open file", proc_missing.stderr)

        regular_file = self.tmp_path / "not_a_dir.html"
        regular_file.write_text("<html><body></body></html>\n", encoding="utf-8")
        proc_file = _run_injector(regular_file, VALID_TOKEN)
        self.assertNotEqual(proc_file.returncode, 0)
        self.assertTrue(proc_file.stderr.strip())
        self.assertNotIn("Traceback", proc_file.stderr)
        self.assertNotIn("can't open file", proc_file.stderr)

    def test_empty_site_dir_with_zero_html_files_fails_closed(self) -> None:
        empty_dir = self.tmp_path / "empty_site"
        empty_dir.mkdir()
        (empty_dir / "robots.txt").write_text("User-agent: *\n", encoding="utf-8")

        proc = _run_injector(empty_dir, VALID_TOKEN)
        self.assertNotEqual(proc.returncode, 0)
        self.assertTrue(proc.stderr.strip())
        self.assertNotIn("Traceback", proc.stderr)
        self.assertNotIn("can't open file", proc.stderr)

    def test_google_site_verification_file_is_skipped_and_untouched(self) -> None:
        site_dir = self.tmp_path / "google_verification_site"
        site_dir.mkdir()
        index = site_dir / "index.html"
        index.write_text(
            "<!doctype html><html><body><p>home</p></body></html>\n",
            encoding="utf-8",
        )
        verify_name = "google4d97eeec31df1a90.html"
        verify_file = site_dir / verify_name
        verify_content = f"google-site-verification: {verify_name}"
        verify_file.write_text(verify_content, encoding="utf-8")

        proc = _run_injector(site_dir, VALID_TOKEN)

        self.assertEqual(proc.returncode, 0, msg=proc.stderr)
        self.assertIn("injected beacon into 1 file(s)", proc.stdout)
        self.assertEqual(verify_file.read_text(encoding="utf-8"), verify_content)
        self.assertEqual(
            len(BEACON_SCRIPT_RE.findall(index.read_text(encoding="utf-8"))), 1
        )

    def test_html_missing_closing_body_fails_and_names_file(self) -> None:
        site_dir = self.tmp_path / "missing_body_site"
        (site_dir / "guides").mkdir(parents=True)
        bad_file = site_dir / "guides" / "broken.html"
        bad_content = "<!doctype html><html><body><p>no closing tag</p></html>\n"
        bad_file.write_text(bad_content, encoding="utf-8")

        proc = _run_injector(site_dir, VALID_TOKEN)

        self.assertNotEqual(proc.returncode, 0)
        self.assertNotIn("Traceback", proc.stderr)
        self.assertIn("broken.html", proc.stderr)
        self.assertEqual(bad_file.read_text(encoding="utf-8"), bad_content)

    def test_symlinked_site_dir_fails_closed_without_modifying_target(self) -> None:
        real_dir = self.tmp_path / "real_site"
        real_dir.mkdir()
        real_html = real_dir / "index.html"
        original = "<!doctype html><html><body></body></html>\n"
        real_html.write_text(original, encoding="utf-8")

        symlink_dir = self.tmp_path / "linked_site"
        symlink_dir.symlink_to(real_dir)

        proc = _run_injector(symlink_dir, VALID_TOKEN)

        self.assertNotEqual(proc.returncode, 0)
        self.assertTrue(proc.stderr.strip())
        self.assertNotIn("Traceback", proc.stderr)
        self.assertNotIn("can't open file", proc.stderr)
        self.assertEqual(real_html.read_text(encoding="utf-8"), original)

    def test_symlinked_html_file_never_modifies_outside_target(self) -> None:
        outside_file = self.tmp_path / "outside.html"
        outside_original = "<!doctype html><html><body><p>outside</p></body></html>\n"
        outside_file.write_text(outside_original, encoding="utf-8")

        # Solo symlinked HTML file: must exit non-zero and leave target untouched.
        solo_dir = self.tmp_path / "solo_symlink_site"
        solo_dir.mkdir()
        (solo_dir / "leak.html").symlink_to(outside_file)

        proc_solo = _run_injector(solo_dir, VALID_TOKEN)
        self.assertNotEqual(proc_solo.returncode, 0)
        self.assertNotIn("Traceback", proc_solo.stderr)
        self.assertNotIn("can't open file", proc_solo.stderr)
        self.assertEqual(outside_file.read_text(encoding="utf-8"), outside_original)

        # Paired with a real HTML file: outside target must still never be modified.
        paired_dir = self.tmp_path / "paired_symlink_site"
        paired_dir.mkdir()
        (paired_dir / "index.html").write_text(
            "<!doctype html><html><body><p>real</p></body></html>\n",
            encoding="utf-8",
        )
        (paired_dir / "leak.html").symlink_to(outside_file)

        proc_paired = _run_injector(paired_dir, VALID_TOKEN)
        self.assertNotIn("Traceback", proc_paired.stderr)
        self.assertNotIn("can't open file", proc_paired.stderr)
        self.assertEqual(outside_file.read_text(encoding="utf-8"), outside_original)


if __name__ == "__main__":
    unittest.main()
