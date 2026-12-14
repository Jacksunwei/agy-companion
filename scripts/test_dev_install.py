#!/usr/bin/env python3
"""Unit tests for scripts/dev_install.py and scripts/dev-install.ps1."""

from __future__ import annotations

import io
import json
import os
import pathlib
import re
import sys
import tempfile
import unittest
from unittest import mock

sys.dont_write_bytecode = True

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import dev_install  # noqa: E402


def _make_fake_repo(root: pathlib.Path, *, with_node_modules: bool = True) -> pathlib.Path:
    plugin_dir = root / "plugin"
    plugin_dir.mkdir(parents=True, exist_ok=True)
    (plugin_dir / "plugin.json").write_text(
        json.dumps({"name": "agy-companion", "version": "0.2.2-dev.11"}),
        encoding="utf-8",
    )
    (root / "Cargo.toml").write_text("[workspace]\nmembers = []\n", encoding="utf-8")
    ui_dir = root / "ui"
    ui_dir.mkdir(parents=True, exist_ok=True)
    if with_node_modules:
        (ui_dir / "node_modules").mkdir(parents=True, exist_ok=True)
    return root


def _make_executable(path: pathlib.Path) -> pathlib.Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
    if os.name != "nt":
        path.chmod(0o755)
    return path


class TestDevInstallFlagsAndValidation(unittest.TestCase):
    def test_help_prints_usage_and_exits_zero(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = pathlib.Path(td).resolve()
            repo = _make_fake_repo(base / "repo")
            out = io.StringIO()
            err = io.StringIO()
            rc = dev_install.main(
                ["--help"],
                repo_root=repo,
                env={"HOME": str(base)},
                stdout=out,
                stderr=err,
            )
            self.assertEqual(rc, 0)
            self.assertIn("Usage: scripts/dev_install.py", out.getvalue())
            self.assertEqual(err.getvalue(), "")

            out2 = io.StringIO()
            rc2 = dev_install.main(
                ["-h"],
                repo_root=repo,
                env={"HOME": str(base)},
                stdout=out2,
                stderr=io.StringIO(),
            )
            self.assertEqual(rc2, 0)
            self.assertIn("Usage: scripts/dev_install.py", out2.getvalue())

    def test_invalid_flag_combinations_fail_closed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = pathlib.Path(td).resolve()
            repo = _make_fake_repo(base / "repo")
            cases = [
                (["--purge"], 1),
                (["--dry-run", "--json"], 2),
                (["--uninstall", "--no-launcher-hook"], 1),
                (["--uninstall", "--no-start-proxy"], 1),
                (["--uninstall", "--force"], 1),
                (["--uninstall", "--skip-ui"], 1),
                (["--config=-foo"], 1),
                (["--config", ""], 1),
                (["--config"], 1),
                (["--plugins-dir="], 1),
                (["--plugins-dir", "   "], 1),
                (["--plugins-dir", "-bad"], 1),
                (["--plugins-dir"], 1),
                (["--unknown-flag"], 1),
            ]
            for argv, expected_rc in cases:
                with self.subTest(argv=argv):
                    err = io.StringIO()
                    rc = dev_install.main(
                        argv,
                        repo_root=repo,
                        env={"HOME": str(base)},
                        stdout=io.StringIO(),
                        stderr=err,
                    )
                    self.assertEqual(rc, expected_rc, err.getvalue())
                    self.assertTrue(err.getvalue().strip())

    def test_env_validation_and_windows_paths(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = pathlib.Path(td).resolve()
            td_str = str(base)
            repo = _make_fake_repo(base / "repo")
            win_profile = base / "win_profile"
            win_local = base / "win_local"
            win_bin = _make_executable(win_local / "agy-companion" / "bin" / "agy-companion.exe")

            # Windows default plugins dir resolves under USERPROFILE\.gemini\config\plugins
            # and --uninstall resolves %LOCALAPPDATA%\agy-companion\bin\agy-companion.exe.
            calls: list[list[str]] = []

            def fake_run(cmd: list[str], **_kw: object) -> int:
                calls.append(cmd)
                return 0

            rc = dev_install.main(
                ["--uninstall", "--json"],
                repo_root=repo,
                env={
                    "USERPROFILE": str(win_profile),
                    "LOCALAPPDATA": str(win_local),
                },
                os_name="nt",
                runner=fake_run,
                stdout=io.StringIO(),
                stderr=io.StringIO(),
            )
            self.assertEqual(rc, 0)
            self.assertEqual(calls, [[str(win_bin), "uninstall", "--json"]])

            # AGY_PLUGINS_DIR blank, CARGO_TARGET_DIR blank, XDG_DATA_HOME '..' traversal,
            # and invalid AGY_COMPANION_BIN values all fail closed.
            bad_envs = [
                ({"HOME": td_str, "AGY_PLUGINS_DIR": "  "}, ["--no-build", "--dry-run"]),
                ({"HOME": td_str, "CARGO_TARGET_DIR": ""}, ["--no-build", "--dry-run"]),
                ({"HOME": td_str, "CARGO_TARGET_DIR": "   "}, ["--no-build", "--dry-run"]),
                ({"HOME": td_str, "XDG_DATA_HOME": "/tmp/../escape"}, ["--no-build", "--dry-run"]),
                ({"HOME": td_str, "AGY_COMPANION_BIN": "   "}, ["--uninstall", "--dry-run"]),
                (
                    {"HOME": td_str, "AGY_COMPANION_BIN": str(base / "missing-bin")},
                    ["--uninstall", "--dry-run"],
                ),
                (
                    {"HOME": td_str, "AGY_COMPANION_BIN": str(base)},
                    ["--uninstall", "--dry-run"],
                ),
                (
                    {
                        "HOME": td_str,
                        "AGY_COMPANION_BIN": str(SCRIPTS_DIR / "dev_install.py"),
                    },
                    ["--uninstall", "--dry-run"],
                ),
            ]
            for env, argv in bad_envs:
                with self.subTest(env=env, argv=argv):
                    err = io.StringIO()
                    rc_bad = dev_install.main(
                        argv,
                        repo_root=repo,
                        env=env,
                        stdout=io.StringIO(),
                        stderr=err,
                    )
                    self.assertNotEqual(rc_bad, 0)
                    self.assertTrue(err.getvalue().strip())

            # AGY_PLUGINS_DIR & CARGO_TARGET_DIR overrides work in dry-run on Windows.
            custom_plugins = base / "custom_plugins"
            custom_target = base / "custom_target"
            out = io.StringIO()
            rc_ovr = dev_install.main(
                ["--no-build", "--dry-run"],
                repo_root=repo,
                env={
                    "USERPROFILE": str(win_profile),
                    "AGY_PLUGINS_DIR": str(custom_plugins),
                    "CARGO_TARGET_DIR": str(custom_target),
                },
                os_name="nt",
                stdout=out,
                stderr=io.StringIO(),
            )
            self.assertEqual(rc_ovr, 0)
            self.assertIn(str(custom_target / "debug" / "agy-companion.exe"), out.getvalue())
            self.assertIn(f"--plugins-dir {custom_plugins}", out.getvalue())


class TestDevInstallGuardsAndCommands(unittest.TestCase):
    def test_overwrite_and_symlink_guards_run_before_builds(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = pathlib.Path(td).resolve()
            repo = _make_fake_repo(base / "repo")
            built_bin = _make_executable(repo / "target" / "debug" / "agy-companion")
            called: list[list[str]] = []

            def should_not_run(cmd: list[str], **_kw: object) -> int:
                called.append(cmd)
                return 0

            # 1. Symlinked plugins_dir fails on install.
            real_dir = base / "real_plugins"
            real_dir.mkdir()
            sym_dir = base / "sym_plugins"
            try:
                os.symlink(real_dir, sym_dir)
            except OSError as exc:
                self.skipTest(f"symlinks unavailable in this environment: {exc}")

            err = io.StringIO()
            rc = dev_install.main(
                ["--plugins-dir", str(sym_dir)],
                repo_root=repo,
                env={"HOME": td},
                os_name="posix",
                which=lambda n: f"/usr/bin/{n}",
                runner=should_not_run,
                stdout=io.StringIO(),
                stderr=err,
            )
            self.assertNotEqual(rc, 0)
            self.assertEqual(called, [])

            # 2. Non-directory plugins_dir fails.
            file_dir = base / "not_a_dir"
            file_dir.write_text("x", encoding="utf-8")
            rc_file = dev_install.main(
                ["--plugins-dir", str(file_dir)],
                repo_root=repo,
                env={"HOME": td},
                os_name="posix",
                which=lambda n: f"/usr/bin/{n}",
                runner=should_not_run,
                stdout=io.StringIO(),
                stderr=io.StringIO(),
            )
            self.assertNotEqual(rc_file, 0)
            self.assertEqual(called, [])

            # 3. Foreign symlink at plugins_dir/agy-companion fails without --force.
            foreign_pdir = base / "foreign_pdir"
            foreign_pdir.mkdir()
            foreign_target = base / "foreign_target"
            foreign_target.mkdir()
            os.symlink(foreign_target, foreign_pdir / "agy-companion")
            rc_foreign = dev_install.main(
                ["--plugins-dir", str(foreign_pdir)],
                repo_root=repo,
                env={"HOME": td},
                os_name="posix",
                which=lambda n: f"/usr/bin/{n}",
                runner=should_not_run,
                stdout=io.StringIO(),
                stderr=io.StringIO(),
            )
            self.assertNotEqual(rc_foreign, 0)
            self.assertEqual(called, [])

            # 4. Real directory without valid agy-companion plugin.json fails unless --force.
            real_pdir = base / "real_pdir"
            non_comp = real_pdir / "agy-companion"
            non_comp.mkdir(parents=True)
            (non_comp / "plugin.json").write_text('{"name":"other"}', encoding="utf-8")
            rc_other = dev_install.main(
                ["--plugins-dir", str(real_pdir)],
                repo_root=repo,
                env={"HOME": td},
                os_name="posix",
                which=lambda n: f"/usr/bin/{n}",
                runner=should_not_run,
                stdout=io.StringIO(),
                stderr=io.StringIO(),
            )
            self.assertNotEqual(rc_other, 0)
            self.assertEqual(called, [])

            # With --force it proceeds.
            rc_forced = dev_install.main(
                ["--no-build", "--force", "--plugins-dir", str(real_pdir)],
                repo_root=repo,
                env={"HOME": td},
                os_name="posix",
                runner=should_not_run,
                stdout=io.StringIO(),
                stderr=io.StringIO(),
            )
            self.assertEqual(rc_forced, 0)
            self.assertEqual(
                called,
                [[str(built_bin), "install", "--channel", "local", "--plugins-dir", str(real_pdir), "--force"]],
            )
            called.clear()

            # 5. Legacy repo symlink auto-migrates by injecting --force.
            legacy_pdir = base / "legacy_pdir"
            legacy_pdir.mkdir()
            os.symlink(repo / "plugin", legacy_pdir / "agy-companion")
            err_mig = io.StringIO()
            rc_mig = dev_install.main(
                ["--no-build", "--plugins-dir", str(legacy_pdir)],
                repo_root=repo,
                env={"HOME": td},
                os_name="posix",
                runner=should_not_run,
                stdout=io.StringIO(),
                stderr=err_mig,
            )
            self.assertEqual(rc_mig, 0)
            self.assertIn("migrating legacy repo symlink", err_mig.getvalue())
            self.assertEqual(
                called,
                [[str(built_bin), "install", "--channel", "local", "--plugins-dir", str(legacy_pdir), "--force"]],
            )

    def test_windows_junction_guard_rejects_junction_plugins_dir(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = pathlib.Path(td).resolve()
            repo = _make_fake_repo(base / "repo")
            junc_dir = base / "junc_plugins"
            junc_dir.mkdir()

            with mock.patch.object(dev_install, "_is_junction", side_effect=lambda p: p == junc_dir):
                err = io.StringIO()
                rc = dev_install.main(
                    ["--no-build", "--plugins-dir", str(junc_dir)],
                    repo_root=repo,
                    env={"USERPROFILE": str(base)},
                    os_name="nt",
                    stdout=io.StringIO(),
                    stderr=err,
                )
            self.assertNotEqual(rc, 0)
            self.assertIn("symlink", err.getvalue().lower())

    def test_build_and_install_commands_for_windows_and_json(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = pathlib.Path(td).resolve()
            repo = _make_fake_repo(base / "repo", with_node_modules=False)
            release_bin = _make_executable(repo / "target" / "release" / "agy-companion.exe")
            pdir = base / "plugins"
            calls: list[tuple[list[str], bool]] = []

            def fake_run(cmd: list[str], *, to_stderr: bool = False) -> int:
                calls.append((cmd, to_stderr))
                return 0

            which_map = {
                "npm": r"C:\Program Files\nodejs\npm.cmd",
                "cargo": r"C:\Users\dev\.cargo\bin\cargo.exe",
            }
            rc = dev_install.main(
                [
                    "--release",
                    "--no-launcher-hook",
                    "--no-start-proxy",
                    "--config",
                    str(base / "cfg.json"),
                    "--plugins-dir",
                    str(pdir),
                    "--json",
                ],
                repo_root=repo,
                env={"USERPROFILE": str(base)},
                os_name="nt",
                which=which_map.get,
                runner=fake_run,
                stdout=io.StringIO(),
                stderr=io.StringIO(),
            )
            self.assertEqual(rc, 0)
            self.assertEqual(
                calls,
                [
                    ([r"C:\Program Files\nodejs\npm.cmd", "--prefix", str(repo / "ui"), "ci"], True),
                    ([r"C:\Program Files\nodejs\npm.cmd", "--prefix", str(repo / "ui"), "run", "build"], True),
                    (
                        [
                            r"C:\Users\dev\.cargo\bin\cargo.exe",
                            "build",
                            "--manifest-path",
                            str(repo / "Cargo.toml"),
                            "--release",
                            "-p",
                            "companion-cli",
                        ],
                        True,
                    ),
                    (
                        [
                            str(release_bin),
                            "install",
                            "--channel",
                            "local",
                            "--config",
                            str(base / "cfg.json"),
                            "--plugins-dir",
                            str(pdir),
                            "--no-launcher-hook",
                            "--no-start-proxy",
                            "--json",
                        ],
                        False,
                    ),
                ],
            )

    def test_skip_ui_skips_npm_and_dry_run_does_not_execute(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = pathlib.Path(td).resolve()
            repo = _make_fake_repo(base / "repo")
            out = io.StringIO()
            calls: list[list[str]] = []

            def fake_run(cmd: list[str], **_kw: object) -> int:
                calls.append(cmd)
                return 0

            rc = dev_install.main(
                ["--skip-ui", "--dry-run", "--plugins-dir", str(base / "p")],
                repo_root=repo,
                env={"USERPROFILE": str(base)},
                os_name="nt",
                runner=fake_run,
                stdout=out,
                stderr=io.StringIO(),
            )
            self.assertEqual(rc, 0)
            self.assertEqual(calls, [])
            rendered = out.getvalue()
            self.assertNotIn("npm", rendered)
            self.assertIn("[dry-run] cargo build", rendered)
            self.assertIn("--features dev-debug", rendered)
            self.assertIn("agy-companion.exe install --channel local", rendered)

    def test_default_dev_install_enables_dev_debug_ui_and_cargo_features(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            base = pathlib.Path(td).resolve()
            repo = _make_fake_repo(base / "repo")
            debug_bin = _make_executable(repo / "target" / "debug" / "agy-companion")
            pdir = base / "plugins"
            calls: list[tuple[list[str], bool]] = []

            def fake_run(cmd: list[str], *, to_stderr: bool = False) -> int:
                calls.append((cmd, to_stderr))
                return 0

            which_map = {
                "npm": "/usr/local/bin/npm",
                "cargo": "/usr/local/bin/cargo",
            }
            rc = dev_install.main(
                ["--plugins-dir", str(pdir)],
                repo_root=repo,
                env={"HOME": str(base)},
                os_name="posix",
                which=which_map.get,
                runner=fake_run,
                stdout=io.StringIO(),
                stderr=io.StringIO(),
            )
            self.assertEqual(rc, 0)
            self.assertEqual(
                calls,
                [
                    (
                        [
                            "/usr/local/bin/npm",
                            "--prefix",
                            str(repo / "ui"),
                            "run",
                            "build",
                            "--",
                            "--mode",
                            "dev-debug",
                        ],
                        False,
                    ),
                    (
                        [
                            "/usr/local/bin/cargo",
                            "build",
                            "--manifest-path",
                            str(repo / "Cargo.toml"),
                            "--features",
                            "dev-debug",
                            "-p",
                            "companion-cli",
                        ],
                        False,
                    ),
                    (
                        [
                            str(debug_bin),
                            "install",
                            "--channel",
                            "local",
                            "--plugins-dir",
                            str(pdir),
                        ],
                        False,
                    ),
                ],
            )


class TestDevInstallHygiene(unittest.TestCase):
    def test_scripts_do_not_reference_config_json(self) -> None:
        for rel in ("scripts/dev_install.py", "scripts/dev-install.ps1"):
            path = REPO_ROOT / rel
            self.assertTrue(path.is_file(), f"missing {rel}")
            text = path.read_text(encoding="utf-8")
            self.assertIsNone(
                re.search(r"config\.json", text, re.IGNORECASE),
                f"{rel} must not reference config.json",
            )


if __name__ == "__main__":
    unittest.main()
