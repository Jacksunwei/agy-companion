#!/usr/bin/env python3
"""Hermetic unit tests for scripts/pr_screenshots.py."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.dont_write_bytecode = True

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import pr_screenshots  # noqa: E402


_TINY_PNG = (
    b"\x89PNG\r\n\x1a\n"
    b"\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89"
    b"\x00\x00\x00\x0cIDATx\x9cc\xf8\xcf\xc0\x00\x00\x03\x01\x01\x00\x18\xdd\x8d\xb0"
    b"\x00\x00\x00\x00IEND\xaeB`\x82"
)


class PrScreenshotsUnitTests(unittest.TestCase):
    def test_parse_viewport_valid_and_invalid(self) -> None:
        self.assertEqual(pr_screenshots.parse_viewport("460x760"), (460, 760))
        self.assertEqual(pr_screenshots.parse_viewport("360X720"), (360, 720))
        for bad in ("", "460", "0x760", "-10x500", "abcxdef", "460x99999"):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    pr_screenshots.parse_viewport(bad)

    def test_parse_csv_choices_deduplicates_and_rejects_unknown(self) -> None:
        self.assertEqual(
            pr_screenshots.parse_csv_choices("monitor, usage, monitor", ("monitor", "usage", "settings")),
            ["monitor", "usage"],
        )
        with self.assertRaises(ValueError):
            pr_screenshots.parse_csv_choices("monitor,unknown", ("monitor", "usage", "settings"))
        with self.assertRaises(ValueError):
            pr_screenshots.parse_csv_choices("", ("dark", "light"))

    def test_ensure_outside_repo_rejects_paths_inside_repo(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = pathlib.Path(td).resolve()
            repo = base / "repo"
            repo.mkdir()
            outside = base / "out"
            outside.mkdir()

            pr_screenshots.ensure_outside_repo(outside, repo)

            for inside in (repo, repo / "screenshots", repo / "ui" / "tmp"):
                with self.subTest(inside=inside):
                    with self.assertRaises(ValueError):
                        pr_screenshots.ensure_outside_repo(inside, repo)

    def test_validate_png_accepts_png_and_rejects_non_png_or_oversized(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            ok_png = root / "ok.png"
            ok_png.write_bytes(_TINY_PNG)
            self.assertEqual(pr_screenshots.validate_png_file(ok_png), ok_png.resolve())

            not_png = root / "bad.png"
            not_png.write_text("not a png", encoding="utf-8")
            with self.assertRaises(ValueError):
                pr_screenshots.validate_png_file(not_png)

            empty = root / "empty.png"
            empty.write_bytes(b"")
            with self.assertRaises(ValueError):
                pr_screenshots.validate_png_file(empty)

            with self.assertRaises(ValueError):
                pr_screenshots.validate_png_file(ok_png, max_bytes=16)

    def test_sanitize_gist_filename(self) -> None:
        self.assertEqual(pr_screenshots.sanitize_gist_filename("before-monitor-dark.png"), "before-monitor-dark.png")
        self.assertEqual(pr_screenshots.sanitize_gist_filename("Monitor (Dark)"), "monitor-dark.png")
        with self.assertRaises(ValueError):
            pr_screenshots.sanitize_gist_filename("...")

    def test_parse_gist_id_from_url(self) -> None:
        self.assertEqual(
            pr_screenshots.parse_gist_id("https://gist.github.com/octocat/0123456789abcdef0123456789abcdef\n"),
            "0123456789abcdef0123456789abcdef",
        )
        self.assertEqual(
            pr_screenshots.parse_gist_id("https://gist.github.com/abcdef0123456789"),
            "abcdef0123456789",
        )
        with self.assertRaises(ValueError):
            pr_screenshots.parse_gist_id("https://github.com/owner/repo")

    def test_render_comparison_markdown_escapes_html_and_builds_side_by_side_table(self) -> None:
        rows = [
            pr_screenshots.ComparisonRow(
                label='Monitor <Dark> & "Test"',
                before_url="https://gist.githubusercontent.com/alice/abc123/raw/deadbeef/before-monitor-dark.png",
                after_url="https://gist.githubusercontent.com/alice/abc123/raw/deadbeef/after-monitor-dark.png",
            ),
            pr_screenshots.ComparisonRow(
                label="Settings (Light)",
                before_url=None,
                after_url="https://gist.githubusercontent.com/alice/abc123/raw/deadbeef/after-settings-light.png",
            ),
        ]
        md = pr_screenshots.render_comparison_markdown(
            rows,
            summary="Rendered at `460x760` (`2x`) with synthetic fixtures.",
            base_label="`origin/main`",
            after_label="PR branch",
            img_width=380,
        )
        self.assertIn("## Before / After Comparison (Synthetic Data)", md)
        self.assertIn("| View | Before (`origin/main`) | After (PR branch) |", md)
        self.assertIn('width="380"', md)
        self.assertIn('alt="Before — Monitor &lt;Dark&gt; &amp; &quot;Test&quot;"', md)
        self.assertIn("https://gist.githubusercontent.com/alice/abc123/raw/deadbeef/after-monitor-dark.png", md)
        self.assertIn("| Settings (Light) | _N/A_ | <img ", md)

    def test_load_pairs_from_manifest_and_pair_flags(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            b1 = root / "before-monitor-dark.png"
            a1 = root / "after-monitor-dark.png"
            b1.write_bytes(_TINY_PNG)
            a1.write_bytes(_TINY_PNG)

            manifest = root / "manifest.json"
            manifest.write_text(
                json.dumps(
                    {
                        "viewport": "460x760",
                        "scale": 2.0,
                        "rows": [
                            {
                                "label": "Monitor (Dark)",
                                "before": str(b1),
                                "after": str(a1),
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )
            pairs = pr_screenshots.load_manifest_pairs(manifest)
            self.assertEqual(len(pairs), 1)
            self.assertEqual(pairs[0].label, "Monitor (Dark)")
            self.assertEqual(pairs[0].before_path, b1.resolve())
            self.assertEqual(pairs[0].after_path, a1.resolve())

            parsed = pr_screenshots.parse_pair_spec(f"Usage (Light)::{b1}::{a1}")
            self.assertEqual(parsed.label, "Usage (Light)")
            self.assertEqual(parsed.before_path, b1.resolve())
            self.assertEqual(parsed.after_path, a1.resolve())

            with self.assertRaises(ValueError):
                pr_screenshots.parse_pair_spec("invalid-pair-without-colons")

    def test_upload_to_secret_gist_happy_path_and_commit_pinned_urls(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            b1 = root / "before-usage-dark.png"
            a1 = root / "after-usage-dark.png"
            b1.write_bytes(_TINY_PNG)
            a1.write_bytes(_TINY_PNG)

            commands: list[list[str]] = []

            def fake_run(cmd: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
                commands.append(cmd)
                if cmd[:3] == ["gh", "api", "user"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="alice\n", stderr="")
                if cmd[:3] == ["gh", "gist", "create"]:
                    self.assertNotIn("--public", cmd)
                    return subprocess.CompletedProcess(
                        cmd,
                        0,
                        stdout="https://gist.github.com/alice/deadbeef0123456789\n",
                        stderr="",
                    )
                if "clone" in cmd:
                    dest = pathlib.Path(cmd[-1])
                    dest.mkdir(parents=True, exist_ok=True)
                    (dest / "README.md").write_text("placeholder", encoding="utf-8")
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                if cmd[-2:] == ["rev-parse", "HEAD"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="11223344556677889900\n", stderr="")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            with mock.patch.object(pr_screenshots.subprocess, "run", side_effect=fake_run):
                result = pr_screenshots.upload_pairs_to_secret_gist(
                    [pr_screenshots.ScreenshotPair("Usage (Dark)", b1, a1)],
                    title="PR #121 synthetic screenshots",
                )

            self.assertEqual(result.owner, "alice")
            self.assertEqual(result.gist_id, "deadbeef0123456789")
            self.assertEqual(result.commit_sha, "11223344556677889900")
            self.assertEqual(len(result.rows), 1)
            self.assertEqual(
                result.rows[0].before_url,
                "https://gist.githubusercontent.com/alice/deadbeef0123456789/raw/11223344556677889900/before-usage-dark.png",
            )
            self.assertEqual(
                result.rows[0].after_url,
                "https://gist.githubusercontent.com/alice/deadbeef0123456789/raw/11223344556677889900/after-usage-dark.png",
            )
            # Ensure gh credential helper is configured for clone and push
            clone_cmds = [c for c in commands if "clone" in c]
            push_cmds = [c for c in commands if "push" in c]
            self.assertEqual(len(clone_cmds), 1)
            self.assertEqual(len(push_cmds), 1)
            self.assertIn("credential.helper=!gh auth git-credential", clone_cmds[0])
            self.assertIn("credential.helper=!gh auth git-credential", push_cmds[0])

    def test_upload_to_secret_gist_cleans_up_gist_on_push_failure(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            b1 = root / "before.png"
            b1.write_bytes(_TINY_PNG)

            commands: list[list[str]] = []

            def fake_run(cmd: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
                commands.append(cmd)
                if cmd[:3] == ["gh", "api", "user"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="alice\n", stderr="")
                if cmd[:3] == ["gh", "gist", "create"]:
                    return subprocess.CompletedProcess(
                        cmd, 0, stdout="https://gist.github.com/alice/cafebabe1234\n", stderr=""
                    )
                if "clone" in cmd:
                    pathlib.Path(cmd[-1]).mkdir(parents=True, exist_ok=True)
                    return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
                if "push" in cmd:
                    return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="remote rejected")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            with mock.patch.object(pr_screenshots.subprocess, "run", side_effect=fake_run):
                with self.assertRaises(RuntimeError):
                    pr_screenshots.upload_pairs_to_secret_gist(
                        [pr_screenshots.ScreenshotPair("Monitor (Dark)", b1, None)],
                        title="PR failure test",
                    )

            delete_cmds = [c for c in commands if c[:3] == ["gh", "gist", "delete"]]
            self.assertEqual(len(delete_cmds), 1)
            self.assertIn("cafebabe1234", delete_cmds[0])

    def test_cli_upload_dry_run_outputs_markdown_without_network(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            b1 = root / "before-settings-light.png"
            a1 = root / "after-settings-light.png"
            b1.write_bytes(_TINY_PNG)
            a1.write_bytes(_TINY_PNG)
            md_out = root / "comment.md"

            buf = io.StringIO()
            with mock.patch.object(pr_screenshots.subprocess, "run") as run_mock:
                with contextlib.redirect_stdout(buf):
                    rc = pr_screenshots.main(
                        [
                            "upload",
                            "--pair",
                            f"Settings (Light)::{b1}::{a1}",
                            "--summary",
                            "Synthetic dry-run check.",
                            "--markdown-out",
                            str(md_out),
                            "--dry-run",
                        ]
                    )
            self.assertEqual(rc, 0)
            run_mock.assert_not_called()
            text = md_out.read_text(encoding="utf-8")
            self.assertEqual(buf.getvalue(), text)
            self.assertIn("## Before / After Comparison (Synthetic Data)", text)
            self.assertIn("Settings (Light)", text)
            self.assertIn("before-settings-light.png", text)
            self.assertIn("after-settings-light.png", text)

    def test_parse_highlight_specs_handles_scoped_unscoped_and_pseudoclasses(self) -> None:
        parsed = pr_screenshots.parse_highlight_specs(
            [
                "usage:.prop-bar",
                "USAGE:.legend-row",
                "button:first-child",
                ".card:has(.prop-bar)",
                "monitor:.session-bar",
            ]
        )
        self.assertEqual(
            pr_screenshots.selectors_for_tab(parsed, "usage"),
            ["button:first-child", ".card:has(.prop-bar)", ".prop-bar", ".legend-row"],
        )
        self.assertEqual(
            pr_screenshots.selectors_for_tab(parsed, "monitor"),
            ["button:first-child", ".card:has(.prop-bar)", ".session-bar"],
        )
        self.assertEqual(
            pr_screenshots.selectors_for_tab(parsed, "settings"),
            ["button:first-child", ".card:has(.prop-bar)"],
        )
        for bad in ("", "   ", "usage:", "monitor:   "):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    pr_screenshots.parse_highlight_specs([bad])

    def test_highlighted_elements_applies_and_clears_on_exit_and_error(self) -> None:
        class FakeSession:
            def __init__(self) -> None:
                self.calls: list[str] = []

            def eval_app(self, js: str) -> int:
                self.calls.append(js)
                return 2

        session = FakeSession()
        with pr_screenshots.highlighted_elements(session, [".prop-bar", ".legend-row"]):
            self.assertEqual(len(session.calls), 1)
            self.assertIn("__agy_pr_highlight_overlay__", session.calls[0])
            self.assertIn(".prop-bar", session.calls[0])
        self.assertEqual(len(session.calls), 2)
        self.assertIn("remove()", session.calls[1])

        session_err = FakeSession()
        with self.assertRaises(RuntimeError):
            with pr_screenshots.highlighted_elements(session_err, [".prop-bar"]):
                raise RuntimeError("boom")
        self.assertEqual(len(session_err.calls), 2)
        self.assertIn("remove()", session_err.calls[1])

    def test_apply_snapshot_version_stamps_copy_without_mutating_original(self) -> None:
        raw = {
            "binary_version": "0.1.0",
            "proxy": {"reachable": True, "version": "0.1.0"},
            "update": {"current_version": "0.1.0", "status": "idle"},
        }
        stamped = pr_screenshots.apply_snapshot_version(raw, "1.4.0")
        self.assertEqual(stamped["binary_version"], "1.4.0")
        self.assertEqual(stamped["proxy"]["version"], "1.4.0")
        self.assertEqual(stamped["update"]["current_version"], "1.4.0")
        self.assertEqual(stamped["update"]["status"], "idle")
        # Original fixture dict must remain untouched.
        self.assertEqual(raw["binary_version"], "0.1.0")
        self.assertEqual(raw["proxy"]["version"], "0.1.0")
        self.assertEqual(raw["update"]["current_version"], "0.1.0")

    def test_load_repo_version_reads_local_and_git_ref_and_rejects_invalid(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = pathlib.Path(td)
            plugin_dir = repo / "plugin"
            plugin_dir.mkdir()
            (plugin_dir / "plugin.json").write_text(
                json.dumps({"version": "1.4.0"}), encoding="utf-8"
            )
            self.assertEqual(pr_screenshots._load_repo_version(repo), "1.4.0")

            with mock.patch.object(
                pr_screenshots,
                "_load_git_html",
                return_value=b'{"version": "1.3.1-dev.2"}',
            ) as mock_git:
                self.assertEqual(
                    pr_screenshots._load_repo_version(repo, "origin/main"),
                    "1.3.1-dev.2",
                )
                mock_git.assert_called_once_with(
                    repo, "origin/main", rel_path="plugin/plugin.json"
                )

            (plugin_dir / "plugin.json").write_text(json.dumps({"version": "  "}), encoding="utf-8")
            with self.assertRaises(ValueError):
                pr_screenshots._load_repo_version(repo)

            (plugin_dir / "plugin.json").write_text(json.dumps({}), encoding="utf-8")
            with self.assertRaises(ValueError):
                pr_screenshots._load_repo_version(repo)


if __name__ == "__main__":
    unittest.main()
