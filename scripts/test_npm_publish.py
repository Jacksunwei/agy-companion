#!/usr/bin/env python3
"""Offline unit tests for scripts/npm_publish.py."""

from __future__ import annotations

import io
import json
import os
import pathlib
import stat
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import npm_publish as npub  # noqa: E402


class FakeClock:
    def __init__(self, start: float = 1000.0) -> None:
        self.now = start
        self.sleeps: list[float] = []

    def time(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.sleeps.append(seconds)
        self.now += seconds


def _make_fake_repo(root: pathlib.Path, version: str = "0.2.0") -> None:
    root.mkdir(parents=True, exist_ok=True)
    (root / "Cargo.toml").write_text(
        f'[workspace]\nmembers = []\n\n[workspace.package]\nversion = "{version}"\n',
        encoding="utf-8",
    )
    (root / "LICENSE").write_text("Apache-2.0\n", encoding="utf-8")
    (root / "README.md").write_text("# agy-companion\n", encoding="utf-8")

    npm_pkg = root / "packages" / "npm" / "agy-companion"
    (npm_pkg / "bin").mkdir(parents=True, exist_ok=True)
    (npm_pkg / "test").mkdir(parents=True, exist_ok=True)
    (npm_pkg / "package.json").write_text(
        json.dumps({"name": "agy-companion", "version": version}, indent=2) + "\n",
        encoding="utf-8",
    )
    (npm_pkg / "bin" / "agy-companion.js").write_text("#!/usr/bin/env node\n", encoding="utf-8")
    (npm_pkg / "bin" / "agyc.js").write_text("#!/usr/bin/env node\n", encoding="utf-8")
    (npm_pkg / "test" / "shim.test.js").write_text("// should not be staged\n", encoding="utf-8")

    # Copy real generate-platform-pkgs.mjs so staging tests exercise the real generator.
    gen_src = REPO_ROOT / "packages" / "npm" / "generate-platform-pkgs.mjs"
    gen_dst = root / "packages" / "npm" / "generate-platform-pkgs.mjs"
    gen_dst.write_text(gen_src.read_text(encoding="utf-8"), encoding="utf-8")


class SemVerTests(unittest.TestCase):
    def test_semver_ordering_and_prereleases(self) -> None:
        self.assertTrue(npub.semver_gt("0.2.1", "0.2.0"))
        self.assertTrue(npub.semver_gt("0.3.0", "0.2.9"))
        self.assertTrue(npub.semver_gt("1.0.0", "0.9.9"))
        self.assertFalse(npub.semver_gt("0.2.0", "0.2.0"))
        self.assertFalse(npub.semver_gt("0.2.0", "0.2.1"))

        # Prerelease precedence per SemVer 2.0.0
        self.assertTrue(npub.semver_gt("1.0.0", "1.0.0-rc.1"))
        self.assertFalse(npub.semver_gt("1.0.0-rc.1", "1.0.0"))
        self.assertTrue(npub.semver_gt("0.2.0", "0.2.0-rc.1"))
        self.assertTrue(npub.semver_gt("0.3.0-rc.1", "0.2.0"))
        self.assertTrue(npub.semver_gt("1.0.0-rc.2", "1.0.0-rc.1"))
        self.assertTrue(npub.semver_gt("1.0.0-rc.10", "1.0.0-rc.2"))
        self.assertTrue(npub.semver_gt("1.0.0-alpha.1", "1.0.0-alpha"))
        self.assertTrue(npub.semver_gt("1.0.0-alpha", "1.0.0-1"))
        self.assertFalse(npub.semver_gt("1.0.0+build.2", "1.0.0+build.1"))

    def test_invalid_semver_rejected(self) -> None:
        for bad in ("", "1.0", "v1.0.0", "01.0.0", "1.0.0-01", "1.0.0\n", "1.0.0-"):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    npub.parse_semver(bad)


class CheckNpmVersionTests(unittest.TestCase):
    def test_check_npm_version_accepts_min_and_newer(self) -> None:
        for ver in ("11.5.1", "11.5.2", "11.6.0", "12.0.0"):
            with self.subTest(ver=ver):
                calls: list[list[str]] = []

                def fake_run(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                    calls.append(argv)
                    return npub.CmdResult(0, f"{ver}\n", "")

                out = io.StringIO()
                got = npub.check_npm_version("11.5.1", run_cmd=fake_run, stream=out)
                self.assertEqual(got, ver)
                self.assertEqual(calls, [["npm", "--version"]])
                self.assertIn("OIDC-ready: true", out.getvalue())

    def test_check_npm_version_fails_closed(self) -> None:
        for res in (
            npub.CmdResult(0, "11.5.0\n", ""),
            npub.CmdResult(0, "10.9.2\n", ""),
            npub.CmdResult(0, "11.5.1-rc.1\n", ""),
            npub.CmdResult(0, "not-a-version\n", ""),
            npub.CmdResult(1, "", "npm not found"),
        ):
            with self.subTest(res=res):
                out = io.StringIO()
                with self.assertRaises(npub.NpmPublishError):
                    npub.check_npm_version(
                        "11.5.1",
                        run_cmd=lambda _argv, _env: res,
                        stream=out,
                    )


class ClassifyFailureTests(unittest.TestCase):
    def test_classify_publish_failure(self) -> None:
        cases = [
            (
                "npm error code E403\n"
                "npm error 403 In most cases, you or one of your dependencies are requesting\n"
                "npm error 403 You cannot publish over the previously published versions: 0.2.0.",
                "published",
            ),
            ("Previously published version 0.2.0 cannot be overwritten", "published"),
            ("Package was previously staged for publication", "staged"),
            ("Version has already been staged", "staged"),
            ("This version is already being staged", "staged"),
            ("Version is already staged", "staged"),
            ("npm error code E409\nnpm error 409 Conflict - PUT", "staged"),
            ("npm error code EPUBLISHCONFLICT\nnpm error 409 Conflict", "published"),
            ("npm ERR! code E409\nnpm ERR! 409 Conflict", "staged"),
            (
                "npm error code E403\n"
                "npm error 403 Forbidden - PUT https://registry.npmjs.org/agy-companion - "
                "Two-factor authentication is required",
                "forbidden",
            ),
            ("NPM ERROR CODE E403", "forbidden"),
            ("npm ERR! code E403\nnpm ERR! 403 Forbidden", "forbidden"),
            ("npm error code ENEEDAUTH\nnpm error This command requires you to be logged in.", "fatal"),
            ("network timeout", "fatal"),
        ]
        for msg, expected in cases:
            with self.subTest(expected=expected, msg=msg[:40]):
                self.assertEqual(npub.classify_publish_failure(msg), expected)


class AuthEnvTests(unittest.TestCase):
    def test_npm_token_creates_0600_npmrc_scrubs_token_and_cleans_up_on_exception(self) -> None:
        captured_path: pathlib.Path | None = None
        with self.assertRaises(RuntimeError):
            with npub.npm_auth_env({"NPM_TOKEN": "npm_tok_test_123", "PATH": "/usr/bin"}) as child_env:
                self.assertNotIn("NPM_TOKEN", child_env)
                cfg = child_env["NPM_CONFIG_USERCONFIG"]
                captured_path = pathlib.Path(cfg)
                self.assertTrue(captured_path.is_file())
                if os.name != "nt":
                    mode = stat.S_IMODE(captured_path.stat().st_mode)
                    self.assertEqual(mode, 0o600)
                self.assertEqual(
                    captured_path.read_text(encoding="utf-8"),
                    "//registry.npmjs.org/:_authToken=npm_tok_test_123\n",
                )
                raise RuntimeError("boom")
        assert captured_path is not None
        self.assertFalse(captured_path.exists())

    def test_empty_or_absent_npm_token_uses_oidc_without_file(self) -> None:
        for base_env in (
            {"NPM_TOKEN": "", "PATH": "/usr/bin"},
            {"NPM_CONFIG_USERCONFIG": "/tmp/preexisting.npmrc", "PATH": "/usr/bin"},
            {"NPM_TOKEN": "   \t ", "NPM_CONFIG_USERCONFIG": "/tmp/preexisting.npmrc"},
        ):
            with self.subTest(base_env=base_env):
                with npub.npm_auth_env(base_env) as child_env:
                    self.assertNotIn("NPM_TOKEN", child_env)
                    self.assertNotIn("NPM_CONFIG_USERCONFIG", child_env)

    def test_multiline_whitespace_or_control_npm_token_rejected(self) -> None:
        for bad in (
            "tok\nevil",
            "tok\revil",
            "tok\x00evil",
            " tok",
            "tok ",
            "tok en",
            "tok\tevil",
            "tok\x7fevil",
        ):
            with self.subTest(bad=repr(bad)):
                with self.assertRaises(npub.NpmPublishError):
                    with npub.npm_auth_env({"NPM_TOKEN": bad}):
                        pass


class StagingTests(unittest.TestCase):
    def test_stage_platform_unix_and_windows(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            repo = root / "repo"
            _make_fake_repo(repo, version="0.2.1-dev.0")

            bin_linux = root / "bin-linux"
            bin_linux.mkdir()
            (bin_linux / "agy-companion").write_bytes(b"ELF-FAKE")

            bin_win = root / "bin-win"
            bin_win.mkdir()
            (bin_win / "agy-companion.exe").write_bytes(b"MZ-FAKE")

            out_dir = root / "platforms"
            staged_linux = npub.stage_platform(
                target="linux-x64",
                bin_dir=bin_linux,
                out_dir=out_dir,
                repo_root=repo,
            )
            self.assertEqual(staged_linux, out_dir / "linux-x64")
            self.assertTrue((staged_linux / "package.json").is_file())
            self.assertTrue((staged_linux / "README.md").is_file())
            self.assertTrue((staged_linux / "LICENSE").is_file())
            exe_linux = staged_linux / "bin" / "agy-companion"
            self.assertEqual(exe_linux.read_bytes(), b"ELF-FAKE")
            if os.name != "nt":
                self.assertEqual(stat.S_IMODE(exe_linux.stat().st_mode), 0o755)

            staged_win = npub.stage_platform(
                target="win32-x64",
                bin_dir=bin_win,
                out_dir=out_dir,
                repo_root=repo,
            )
            exe_win = staged_win / "bin" / "agy-companion.exe"
            self.assertEqual(exe_win.read_bytes(), b"MZ-FAKE")
            manifest = json.loads((staged_win / "package.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["name"], "@agy-companion/win32-x64")
            self.assertEqual(manifest["version"], "0.2.1-dev.0")

    def test_stage_platform_rejects_invalid_target_and_missing_or_empty_binary(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            repo = root / "repo"
            _make_fake_repo(repo)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            out_dir = root / "platforms"

            with self.assertRaises(npub.NpmPublishError):
                npub.stage_platform(
                    target="freebsd-x64",
                    bin_dir=bin_dir,
                    out_dir=out_dir,
                    repo_root=repo,
                )
            with self.assertRaises(npub.NpmPublishError):
                npub.stage_platform(
                    target="linux-x64",
                    bin_dir=bin_dir,
                    out_dir=out_dir,
                    repo_root=repo,
                )
            (bin_dir / "agy-companion").write_bytes(b"")
            with self.assertRaises(npub.NpmPublishError):
                npub.stage_platform(
                    target="linux-x64",
                    bin_dir=bin_dir,
                    out_dir=out_dir,
                    repo_root=repo,
                )
            if os.name != "nt":
                real_bin = root / "real-bin"
                real_bin.write_bytes(b"ELF")
                sym_bin = bin_dir / "agy-companion"
                sym_bin.unlink()
                sym_bin.symlink_to(real_bin)
                with self.assertRaises(npub.NpmPublishError):
                    npub.stage_platform(
                        target="linux-x64",
                        bin_dir=bin_dir,
                        out_dir=out_dir,
                        repo_root=repo,
                    )

    def test_stage_meta_copies_only_publish_files(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            repo = root / "repo"
            _make_fake_repo(repo, version="0.2.0")
            out_dir = root / "meta"

            staged = npub.stage_meta(out_dir=out_dir, repo_root=repo)
            self.assertEqual(staged, out_dir)
            self.assertTrue((out_dir / "package.json").is_file())
            self.assertTrue((out_dir / "README.md").is_file())
            self.assertTrue((out_dir / "LICENSE").is_file())
            for name in ("agy-companion.js", "agyc.js"):
                js_bin = out_dir / "bin" / name
                self.assertTrue(js_bin.is_file())
                if os.name != "nt":
                    self.assertEqual(stat.S_IMODE(js_bin.stat().st_mode), 0o755)
            self.assertFalse((out_dir / "test").exists())


class TarballProbeTests(unittest.TestCase):
    def test_tarball_ok_retries_and_checks_status(self) -> None:
        clock = FakeClock()
        statuses = [404, 200]

        def fake_run(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
            return npub.CmdResult(0, "https://registry.npmjs.org/pkg/-/pkg-0.2.0.tgz\n", "")

        def fake_head(url: str, timeout: float) -> int:
            self.assertEqual(timeout, 10.0)
            return statuses.pop(0)

        ok = npub.tarball_ok(
            "@agy-companion/linux-x64",
            "0.2.0",
            registry=npub.DEFAULT_REGISTRY,
            run_cmd=fake_run,
            env={},
            http_head=fake_head,
            sleep=clock.sleep,
        )
        self.assertTrue(ok)
        self.assertEqual(clock.sleeps, [3])

    def test_tarball_ok_fails_on_missing_url_or_repeated_500(self) -> None:
        clock = FakeClock()
        ok_missing = npub.tarball_ok(
            "@agy-companion/linux-x64",
            "0.2.0",
            registry=npub.DEFAULT_REGISTRY,
            run_cmd=lambda _a, _e: npub.CmdResult(0, "", ""),
            env={},
            http_head=lambda _u, _t: 200,
            sleep=clock.sleep,
        )
        self.assertFalse(ok_missing)

        ok_500 = npub.tarball_ok(
            "@agy-companion/linux-x64",
            "0.2.0",
            registry=npub.DEFAULT_REGISTRY,
            run_cmd=lambda _a, _e: npub.CmdResult(0, "https://registry.npmjs.org/x.tgz\n", ""),
            env={},
            http_head=lambda _u, _t: 500,
            sleep=clock.sleep,
        )
        self.assertFalse(ok_500)
        self.assertEqual(clock.sleeps, [3])

    def test_tarball_ok_propagates_npm_publish_error_without_sleeping(self) -> None:
        clock = FakeClock()
        with self.assertRaises(npub.NpmPublishError):
            npub.tarball_ok(
                "@agy-companion/linux-x64",
                "0.2.0",
                registry=npub.DEFAULT_REGISTRY,
                run_cmd=lambda _a, _e: npub.CmdResult(0, "http://evil.example.com/x.tgz\n", ""),
                env={},
                http_head=npub._default_http_head,
                sleep=clock.sleep,
            )
        self.assertEqual(clock.sleeps, [])


class PublishPlatformTests(unittest.TestCase):
    def _make_pkg_dir(self, root: pathlib.Path) -> pathlib.Path:
        pkg_dir = root / "linux-x64"
        pkg_dir.mkdir(parents=True, exist_ok=True)
        (pkg_dir / "package.json").write_text('{"name":"@agy-companion/linux-x64"}', encoding="utf-8")
        return pkg_dir

    def test_publish_platform_happy_path_with_staged_delay_and_poll_floor(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_pkg_dir(pathlib.Path(td))
            clock = FakeClock()
            state = {
                "published": False,
                "poll_checks": 0,
            }
            commands: list[list[str]] = []

            def fake_run(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                commands.append(argv)
                if argv[:2] == ["npm", "view"]:
                    pkg_arg = argv[2]
                    field = argv[3]
                    if field == "dist-tags.latest":
                        return npub.CmdResult(0, "0.2.0\n", "")
                    if pkg_arg == "@agy-companion/linux-x64@0.2.1":
                        if not state["published"]:
                            return npub.CmdResult(1, "", "E404")
                        if field == "version":
                            state["poll_checks"] += 1
                            if state["poll_checks"] >= 2:
                                return npub.CmdResult(0, "0.2.1\n", "")
                            return npub.CmdResult(1, "", "E404")
                        if field == "dist.tarball":
                            return npub.CmdResult(
                                0,
                                "https://registry.npmjs.org/@agy-companion/linux-x64/-/linux-x64-0.2.1.tgz\n",
                                "",
                            )
                if argv[:2] == ["npm", "publish"]:
                    state["published"] = True
                    return npub.CmdResult(0, "+ @agy-companion/linux-x64@0.2.1\n", "")
                raise AssertionError(f"Unexpected cmd: {argv}")

            out = io.StringIO()
            rc = npub.publish_platform(
                target="linux-x64",
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={
                    "NPM_PLATFORM_POLL_INTERVAL_SECS": "5",  # must be floored to 60
                    "NPM_PLATFORM_WAIT_SECS": "300",
                },
                run_cmd=fake_run,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out,
            )
            self.assertEqual(rc, 0)
            self.assertIn("60s", out.getvalue())
            self.assertEqual(clock.sleeps, [60])
            self.assertIn("PASS", out.getvalue())
            self.assertTrue(any(cmd[:2] == ["npm", "publish"] for cmd in commands))

    def test_publish_platform_skips_if_already_published_and_handles_e409_staged(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_pkg_dir(pathlib.Path(td))
            clock = FakeClock()

            # Case 1: Already resolves -> skip publish
            publish_calls = 0

            def fake_run_skip(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                nonlocal publish_calls
                if argv[:2] == ["npm", "publish"]:
                    publish_calls += 1
                    return npub.CmdResult(0, "", "")
                if argv[:2] == ["npm", "view"]:
                    if argv[3] == "dist-tags.latest":
                        return npub.CmdResult(0, "0.2.0\n", "")
                    if argv[3] == "version":
                        return npub.CmdResult(0, "0.2.1\n", "")
                    if argv[3] == "dist.tarball":
                        return npub.CmdResult(0, "https://registry.npmjs.org/x.tgz\n", "")
                raise AssertionError(argv)

            out = io.StringIO()
            rc = npub.publish_platform(
                target="linux-x64",
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={},
                run_cmd=fake_run_skip,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out,
            )
            self.assertEqual(rc, 0)
            self.assertEqual(publish_calls, 0)
            self.assertIn("Skipping @agy-companion/linux-x64@0.2.1", out.getvalue())

            # Case 2: E409 staged -> warn & continue to polling
            checks = 0

            def fake_run_e409(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                nonlocal checks
                if argv[:2] == ["npm", "publish"]:
                    return npub.CmdResult(1, "", "npm error code E409\nnpm error 409 Conflict")
                if argv[:2] == ["npm", "view"]:
                    if argv[3] == "dist-tags.latest":
                        return npub.CmdResult(0, "0.2.0\n", "")
                    if argv[3] == "version":
                        checks += 1
                        return npub.CmdResult(0, "0.2.1\n", "") if checks >= 2 else npub.CmdResult(1, "", "E404")
                    if argv[3] == "dist.tarball":
                        return npub.CmdResult(0, "https://registry.npmjs.org/x.tgz\n", "")
                raise AssertionError(argv)

            out2 = io.StringIO()
            rc2 = npub.publish_platform(
                target="linux-x64",
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={},
                run_cmd=fake_run_e409,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out2,
            )
            self.assertEqual(rc2, 0)
            self.assertIn("::warning::", out2.getvalue())

            # Case 3: "published" conflict -> warn & continue to polling
            pub_checks = 0

            def fake_run_published(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                nonlocal pub_checks
                if argv[:2] == ["npm", "publish"]:
                    return npub.CmdResult(
                        1,
                        "",
                        "npm error code E403\n"
                        "npm error 403 You cannot publish over the previously published versions: 0.2.1.",
                    )
                if argv[:2] == ["npm", "view"]:
                    if argv[3] == "dist-tags.latest":
                        return npub.CmdResult(0, "0.2.0\n", "")
                    if argv[3] == "version":
                        pub_checks += 1
                        return (
                            npub.CmdResult(0, "0.2.1\n", "")
                            if pub_checks >= 2
                            else npub.CmdResult(1, "", "E404")
                        )
                    if argv[3] == "dist.tarball":
                        return npub.CmdResult(0, "https://registry.npmjs.org/x.tgz\n", "")
                raise AssertionError(argv)

            out3 = io.StringIO()
            rc3 = npub.publish_platform(
                target="linux-x64",
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={},
                run_cmd=fake_run_published,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out3,
            )
            self.assertEqual(rc3, 0)
            self.assertIn("(published)", out3.getvalue())

    def test_publish_platform_aborts_on_downgrade_e403_and_timeout(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_pkg_dir(pathlib.Path(td))
            clock = FakeClock()

            # Downgrade guard
            out_dg = io.StringIO()
            rc_dg = npub.publish_platform(
                target="linux-x64",
                pkg_dir=pkg_dir,
                version="0.2.0",
                env={},
                run_cmd=lambda a, _e: npub.CmdResult(0, "0.3.0\n", "") if a[3] == "dist-tags.latest" else AssertionError(a),
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out_dg,
            )
            self.assertEqual(rc_dg, 1)
            self.assertIn("predates the current release", out_dg.getvalue())

            # E403 forbidden aborts immediately with original exit code (e.g. 2)
            def fake_run_e403(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                if argv[:2] == ["npm", "view"]:
                    return npub.CmdResult(1, "", "E404")
                if argv[:2] == ["npm", "publish"]:
                    return npub.CmdResult(2, "", "npm error code E403\nnpm error 403 Forbidden")
                raise AssertionError(argv)

            out_403 = io.StringIO()
            rc_403 = npub.publish_platform(
                target="linux-x64",
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={},
                run_cmd=fake_run_e403,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out_403,
            )
            self.assertEqual(rc_403, 2)
            self.assertIn("::error::", out_403.getvalue())

            # Poll timeout prints table and returns 1
            def fake_run_timeout(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                if argv[:2] == ["npm", "publish"]:
                    return npub.CmdResult(0, "+ published", "")
                if argv[:2] == ["npm", "view"]:
                    return npub.CmdResult(1, "", "E404")
                raise AssertionError(argv)

            out_to = io.StringIO()
            rc_to = npub.publish_platform(
                target="linux-x64",
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={"NPM_PLATFORM_WAIT_SECS": "60"},
                run_cmd=fake_run_timeout,
                http_head=lambda _u, _t: 404,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out_to,
            )
            self.assertEqual(rc_to, 1)
            self.assertIn("PACKAGE", out_to.getvalue())
            self.assertIn("FAIL", out_to.getvalue())

    def test_publish_platform_passes_custom_registry_to_publish_and_view(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_pkg_dir(pathlib.Path(td))
            clock = FakeClock()
            commands: list[list[str]] = []

            def fake_run(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                commands.append(argv)
                if argv[:2] == ["npm", "view"]:
                    if argv[3] == "dist-tags.latest":
                        return npub.CmdResult(0, "0.2.0\n", "")
                    if argv[3] == "version":
                        return npub.CmdResult(0, "0.2.1\n", "") if len(commands) > 2 else npub.CmdResult(1, "", "E404")
                    if argv[3] == "dist.tarball":
                        return npub.CmdResult(0, "http://127.0.0.1:4873/x.tgz\n", "")
                if argv[:2] == ["npm", "publish"]:
                    return npub.CmdResult(0, "+ @agy-companion/linux-x64@0.2.1\n", "")
                raise AssertionError(argv)

            out = io.StringIO()
            rc = npub.publish_platform(
                target="linux-x64",
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={"NPM_REGISTRY": "http://127.0.0.1:4873"},
                run_cmd=fake_run,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out,
            )
            self.assertEqual(rc, 0)
            publish_cmds = [c for c in commands if c[:2] == ["npm", "publish"]]
            self.assertEqual(len(publish_cmds), 1)
            self.assertIn("--registry=http://127.0.0.1:4873/", publish_cmds[0])


class PublishMetaTests(unittest.TestCase):
    def _make_meta_dir(self, root: pathlib.Path) -> pathlib.Path:
        pkg_dir = root / "meta"
        pkg_dir.mkdir(parents=True, exist_ok=True)
        (pkg_dir / "package.json").write_text('{"name":"agy-companion"}', encoding="utf-8")
        return pkg_dir

    def _assert_no_dist_tag_cmds(self, cmds: list[list[str]]) -> None:
        self.assertFalse(
            any(len(c) >= 2 and c[:2] == ["npm", "dist-tag"] for c in cmds),
            msg=f"Unexpected npm dist-tag command in {cmds!r}",
        )

    def test_publish_meta_happy_path_publishes_directly_to_latest_with_no_dist_tag(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_meta_dir(pathlib.Path(td))
            clock = FakeClock()
            state = {
                "meta_published": False,
                "meta_latest": "0.2.0",
                "meta_checks": 0,
            }
            cmds: list[list[str]] = []

            def fake_run(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                cmds.append(argv)
                if argv[:2] == ["npm", "publish"]:
                    state["meta_published"] = True
                    state["meta_latest"] = "0.2.1"
                    return npub.CmdResult(0, "+ agy-companion@0.2.1\n", "")
                if argv[:2] == ["npm", "view"]:
                    pkg_arg = argv[2]
                    field = argv[3]
                    self.assertNotEqual(field, "dist-tags.next")
                    if pkg_arg == "agy-companion":
                        if field == "dist-tags.latest":
                            return npub.CmdResult(0, f"{state['meta_latest']}\n", "")
                    if pkg_arg == "agy-companion@0.2.1":
                        if not state["meta_published"]:
                            return npub.CmdResult(1, "", "E404")
                        if field == "version":
                            state["meta_checks"] += 1
                            return (
                                npub.CmdResult(0, "0.2.1\n", "")
                                if state["meta_checks"] >= 2
                                else npub.CmdResult(1, "", "E404")
                            )
                        if field == "dist.tarball":
                            return npub.CmdResult(
                                0, "https://registry.npmjs.org/agy-companion/-/0.2.1.tgz\n", ""
                            )
                    if pkg_arg.startswith("@agy-companion/"):
                        if field == "dist-tags.latest":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "version":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/plat.tgz\n", "")
                raise AssertionError(f"Unexpected cmd: {argv}")

            out = io.StringIO()
            rc = npub.publish_meta(
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={},
                run_cmd=fake_run,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out,
            )
            self.assertEqual(rc, 0)
            self._assert_no_dist_tag_cmds(cmds)
            publish_cmds = [c for c in cmds if c[:2] == ["npm", "publish"]]
            self.assertEqual(len(publish_cmds), 1)
            self.assertNotIn("--tag", publish_cmds[0])
            self.assertIn("agy-companion@0.2.1 is live on the latest dist-tag", out.getvalue())
            self.assertNotIn("NEXT", out.getvalue())
            self.assertEqual(clock.sleeps, [60])

    def test_publish_meta_belt_and_braces_platform_gate_polls_and_aborts_before_publish(self) -> None:
        # Case 1: Transient delay on one platform package -> polls, then publishes meta to latest
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_meta_dir(pathlib.Path(td))
            clock = FakeClock()
            state = {"arm64_checks": 0, "meta_published": False}
            cmds: list[list[str]] = []

            def fake_run_delayed(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                cmds.append(argv)
                if argv[:2] == ["npm", "publish"]:
                    self.assertGreaterEqual(state["arm64_checks"], 2)
                    state["meta_published"] = True
                    return npub.CmdResult(0, "+ agy-companion@0.2.1\n", "")
                if argv[:2] == ["npm", "view"]:
                    pkg_arg, field = argv[2], argv[3]
                    if pkg_arg == "agy-companion" and field == "dist-tags.latest":
                        val = "0.2.1" if state["meta_published"] else "0.2.0"
                        return npub.CmdResult(0, f"{val}\n", "")
                    if pkg_arg == "agy-companion@0.2.1":
                        if not state["meta_published"]:
                            return npub.CmdResult(1, "", "E404")
                        if field == "version":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/meta.tgz\n", "")
                    if pkg_arg.startswith("@agy-companion/linux-arm64@"):
                        if field == "version":
                            state["arm64_checks"] += 1
                            return (
                                npub.CmdResult(0, "0.2.1\n", "")
                                if state["arm64_checks"] >= 2
                                else npub.CmdResult(1, "", "E404")
                            )
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/arm64.tgz\n", "")
                    if pkg_arg.startswith("@agy-companion/"):
                        if field == "dist-tags.latest":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "version":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/plat.tgz\n", "")
                raise AssertionError(argv)

            out = io.StringIO()
            rc = npub.publish_meta(
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={"NPM_PLATFORM_WAIT_SECS": "300"},
                run_cmd=fake_run_delayed,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out,
            )
            self.assertEqual(rc, 0)
            self._assert_no_dist_tag_cmds(cmds)
            publish_cmds = [c for c in cmds if c[:2] == ["npm", "publish"]]
            self.assertEqual(len(publish_cmds), 1)
            self.assertNotIn("--tag", publish_cmds[0])
            self.assertEqual(clock.sleeps, [60])

        # Case 2: Platform tarball unavailable until deadline -> aborts without publishing meta
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_meta_dir(pathlib.Path(td))
            clock = FakeClock()
            cmds2: list[list[str]] = []

            def fake_run_plat_unservable(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                cmds2.append(argv)
                if argv[:2] == ["npm", "view"]:
                    pkg_arg, field = argv[2], argv[3]
                    if field == "dist-tags.latest":
                        return npub.CmdResult(0, "0.2.0\n", "")
                    if field == "version":
                        return npub.CmdResult(0, "0.2.1\n", "")
                    if field == "dist.tarball":
                        if pkg_arg.startswith("@agy-companion/win32-x64@"):
                            return npub.CmdResult(0, "https://registry.npmjs.org/win32.tgz\n", "")
                        return npub.CmdResult(0, "https://registry.npmjs.org/plat.tgz\n", "")
                raise AssertionError(argv)

            def fake_head_win_down(url: str, _timeout: float) -> int:
                return 404 if "win32.tgz" in url else 200

            out2 = io.StringIO()
            rc2 = npub.publish_meta(
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={"NPM_PLATFORM_WAIT_SECS": "60"},
                run_cmd=fake_run_plat_unservable,
                http_head=fake_head_win_down,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out2,
            )
            self.assertEqual(rc2, 1)
            self._assert_no_dist_tag_cmds(cmds2)
            self.assertFalse(
                any(c[:2] == ["npm", "publish"] for c in cmds2),
                msg=f"Meta package must not be published when platform gate fails: {cmds2!r}",
            )
            self.assertIn("aborting before publishing agy-companion", out2.getvalue())
            self.assertIn("FAIL", out2.getvalue())

    def test_publish_meta_concurrent_newer_latest_warns_without_dist_tag(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_meta_dir(pathlib.Path(td))
            clock = FakeClock()
            state = {"latest": "0.2.0", "poll": 0}
            cmds: list[list[str]] = []

            def fake_run(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                cmds.append(argv)
                if argv[:2] == ["npm", "publish"]:
                    return npub.CmdResult(0, "+ agy-companion@0.2.1", "")
                if argv[:2] == ["npm", "view"]:
                    pkg_arg, field = argv[2], argv[3]
                    if pkg_arg == "agy-companion":
                        if field == "dist-tags.latest":
                            return npub.CmdResult(0, f"{state['latest']}\n", "")
                    if pkg_arg == "agy-companion@0.2.1":
                        state["poll"] += 1
                        if state["poll"] >= 2:
                            state["latest"] = "0.2.2"  # newer release landed concurrently!
                        if field == "version":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/meta.tgz\n", "")
                    if pkg_arg.startswith("@agy-companion/"):
                        if field == "dist-tags.latest":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "version":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/p.tgz\n", "")
                raise AssertionError(argv)

            out = io.StringIO()
            rc = npub.publish_meta(
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={},
                run_cmd=fake_run,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out,
            )
            self.assertEqual(rc, 0)
            self._assert_no_dist_tag_cmds(cmds)
            self.assertIn("a newer release owns it", out.getvalue())

    def test_publish_meta_informational_platform_table_on_post_publish_transient_miss(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_meta_dir(pathlib.Path(td))
            clock = FakeClock()
            state = {"meta_published": False}
            cmds: list[list[str]] = []

            def fake_run_transient_plat(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                cmds.append(argv)
                if argv[:2] == ["npm", "publish"]:
                    state["meta_published"] = True
                    return npub.CmdResult(0, "", "")
                if argv[:2] == ["npm", "view"]:
                    pkg_arg, field = argv[2], argv[3]
                    if pkg_arg == "agy-companion" and field == "dist-tags.latest":
                        val = "0.2.1" if state["meta_published"] else "0.2.0"
                        return npub.CmdResult(0, f"{val}\n", "")
                    if pkg_arg == "agy-companion@0.2.1":
                        if not state["meta_published"]:
                            return npub.CmdResult(1, "", "E404")
                        if field == "version":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/m.tgz\n", "")
                    if pkg_arg.startswith("@agy-companion/win32-x64@"):
                        if state["meta_published"]:
                            return npub.CmdResult(1, "", "transient CDN miss")
                        if field == "version":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/p.tgz\n", "")
                    if pkg_arg.startswith("@agy-companion/"):
                        if field == "dist-tags.latest":
                            return npub.CmdResult(0, "0.2.0\n", "")
                        if field == "version":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/p.tgz\n", "")
                raise AssertionError(argv)

            out_ok = io.StringIO()
            rc_ok = npub.publish_meta(
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={},
                run_cmd=fake_run_transient_plat,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out_ok,
            )
            self.assertEqual(rc_ok, 0)
            self._assert_no_dist_tag_cmds(cmds)
            self.assertIn("@agy-companion/win32-x64", out_ok.getvalue())
            self.assertIn("FAIL", out_ok.getvalue())
            self.assertIn("PASS", out_ok.getvalue())

    def test_publish_meta_downgrade_guard_on_platform_or_meta_aborts_without_publish(self) -> None:
        for pkg_target, bad_latest, expected_msg in (
            ("@agy-companion/linux-x64", "0.3.0", "predates the current release"),
            ("agy-companion", "0.3.0", "predates the current release"),
            ("agy-companion", "not-semver", "invalid SemVer"),
        ):
            with self.subTest(pkg_target=pkg_target, bad_latest=bad_latest):
                with tempfile.TemporaryDirectory() as td:
                    pkg_dir = self._make_meta_dir(pathlib.Path(td))
                    clock = FakeClock()
                    cmds: list[list[str]] = []

                    def fake_run(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                        cmds.append(argv)
                        if argv[:2] == ["npm", "view"] and argv[2] == pkg_target:
                            return npub.CmdResult(0, f"{bad_latest}\n", "")
                        if argv[:2] == ["npm", "view"]:
                            return npub.CmdResult(0, "0.2.0\n", "")
                        raise AssertionError(argv)

                    out = io.StringIO()
                    rc = npub.publish_meta(
                        pkg_dir=pkg_dir,
                        version="0.2.1",
                        env={},
                        run_cmd=fake_run,
                        http_head=lambda _u, _t: 200,
                        clock=clock.time,
                        sleep=clock.sleep,
                        stream=out,
                    )
                    self.assertEqual(rc, 1)
                    self.assertIn(expected_msg, out.getvalue())
                    self.assertFalse(
                        any(c[:2] == ["npm", "publish"] for c in cmds),
                        msg=f"Unexpected npm publish when downgrade guard triggered: {cmds!r}",
                    )
                    self._assert_no_dist_tag_cmds(cmds)

    def test_publish_meta_unservable_meta_tarball_fails_closed(self) -> None:
        for mode in ("tarball_404", "version_404"):
            with self.subTest(mode=mode):
                with tempfile.TemporaryDirectory() as td:
                    pkg_dir = self._make_meta_dir(pathlib.Path(td))
                    clock = FakeClock()
                    state = {"meta_published": False}
                    cmds: list[list[str]] = []

                    def fake_run(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                        cmds.append(argv)
                        if argv[:2] == ["npm", "publish"]:
                            state["meta_published"] = True
                            return npub.CmdResult(0, "+ agy-companion@0.2.1\n", "")
                        if argv[:2] == ["npm", "view"]:
                            pkg_arg, field = argv[2], argv[3]
                            if field == "dist-tags.latest":
                                val = "0.2.1" if state["meta_published"] else "0.2.0"
                                return npub.CmdResult(0, f"{val}\n", "")
                            if pkg_arg.startswith("@agy-companion/"):
                                if field == "version":
                                    return npub.CmdResult(0, "0.2.1\n", "")
                                if field == "dist.tarball":
                                    return npub.CmdResult(
                                        0, "https://registry.npmjs.org/plat.tgz\n", ""
                                    )
                            if pkg_arg == "agy-companion@0.2.1":
                                if not state["meta_published"]:
                                    return npub.CmdResult(1, "", "E404")
                                if mode == "version_404":
                                    return npub.CmdResult(1, "", "E404")
                                if field == "version":
                                    return npub.CmdResult(0, "0.2.1\n", "")
                                if field == "dist.tarball":
                                    return npub.CmdResult(
                                        0, "https://registry.npmjs.org/meta.tgz\n", ""
                                    )
                        raise AssertionError(argv)

                    def fake_head(url: str, _timeout: float) -> int:
                        return 404 if "meta.tgz" in url else 200

                    out = io.StringIO()
                    rc = npub.publish_meta(
                        pkg_dir=pkg_dir,
                        version="0.2.1",
                        env={"NPM_PLATFORM_WAIT_SECS": "60"},
                        run_cmd=fake_run,
                        http_head=fake_head,
                        clock=clock.time,
                        sleep=clock.sleep,
                        stream=out,
                    )
                    self.assertEqual(rc, 1)
                    self._assert_no_dist_tag_cmds(cmds)
                    publish_cmds = [c for c in cmds if c[:2] == ["npm", "publish"]]
                    self.assertEqual(len(publish_cmds), 1)
                    self.assertNotIn("--tag", publish_cmds[0])
                    self.assertIn("tarball was not servable", out.getvalue())
                    self.assertNotIn("is live on the latest dist-tag", out.getvalue())

    def test_publish_meta_e403_aborts_empty_latest_fails_and_npm_token_cleans_up(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg_dir = self._make_meta_dir(pathlib.Path(td))
            clock = FakeClock()
            seen_userconfigs: list[pathlib.Path] = []
            cmds_403: list[list[str]] = []

            def fake_run_403(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                cmds_403.append(argv)
                self.assertNotIn("NPM_TOKEN", env)
                seen_userconfigs.append(pathlib.Path(env["NPM_CONFIG_USERCONFIG"]))
                if argv[:2] == ["npm", "view"]:
                    pkg_arg, field = argv[2], argv[3]
                    if pkg_arg.startswith("@agy-companion/"):
                        if field == "version":
                            return npub.CmdResult(0, "0.2.1\n", "")
                        if field == "dist.tarball":
                            return npub.CmdResult(0, "https://registry.npmjs.org/plat.tgz\n", "")
                    return npub.CmdResult(1, "", "E404")
                if argv[:2] == ["npm", "publish"]:
                    return npub.CmdResult(7, "", "npm error code E403\nnpm error 403 Forbidden")
                raise AssertionError(argv)

            out_403 = io.StringIO()
            rc_403 = npub.publish_meta(
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={"NPM_TOKEN": "tok_temp_123"},
                run_cmd=fake_run_403,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out_403,
            )
            self.assertEqual(rc_403, 7)
            self._assert_no_dist_tag_cmds(cmds_403)
            self.assertTrue(seen_userconfigs)
            self.assertFalse(seen_userconfigs[0].exists())

            # Empty meta_latest after publish -> exit 1
            cmds_emp: list[list[str]] = []

            def fake_run_empty_latest(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                cmds_emp.append(argv)
                if argv[:2] == ["npm", "publish"]:
                    return npub.CmdResult(0, "", "")
                if argv[:2] == ["npm", "view"]:
                    pkg_arg, field = argv[2], argv[3]
                    if pkg_arg == "agy-companion" and field == "dist-tags.latest":
                        return npub.CmdResult(0, "\n", "")
                    if pkg_arg == "agy-companion@0.2.1" and field == "version":
                        return npub.CmdResult(0, "0.2.1\n", "")
                    if pkg_arg == "agy-companion@0.2.1" and field == "dist.tarball":
                        return npub.CmdResult(0, "https://registry.npmjs.org/m.tgz\n", "")
                    if pkg_arg.startswith("@agy-companion/") and field == "version":
                        return npub.CmdResult(0, "0.2.1\n", "")
                    if pkg_arg.startswith("@agy-companion/") and field == "dist.tarball":
                        return npub.CmdResult(0, "https://registry.npmjs.org/p.tgz\n", "")
                    return npub.CmdResult(0, "0.2.1\n", "")
                raise AssertionError(argv)

            out_emp = io.StringIO()
            rc_emp = npub.publish_meta(
                pkg_dir=pkg_dir,
                version="0.2.1",
                env={},
                run_cmd=fake_run_empty_latest,
                http_head=lambda _u, _t: 200,
                clock=clock.time,
                sleep=clock.sleep,
                stream=out_emp,
            )
            self.assertEqual(rc_emp, 1)
            self._assert_no_dist_tag_cmds(cmds_emp)
            self.assertIn("has no latest dist-tag", out_emp.getvalue())

    def test_publish_meta_fails_when_latest_remains_older_or_unparseable_after_publish(self) -> None:
        for stale_latest in ("0.2.0", "not-semver"):
            with self.subTest(stale_latest=stale_latest):
                with tempfile.TemporaryDirectory() as td:
                    pkg_dir = self._make_meta_dir(pathlib.Path(td))
                    clock = FakeClock()
                    state = {"published": False}
                    cmds: list[list[str]] = []

                    def fake_run(argv: list[str], env: dict[str, str]) -> npub.CmdResult:
                        cmds.append(argv)
                        if argv[:2] == ["npm", "publish"]:
                            state["published"] = True
                            return npub.CmdResult(0, "+ agy-companion@0.2.1\n", "")
                        if argv[:2] == ["npm", "view"]:
                            pkg_arg, field = argv[2], argv[3]
                            if pkg_arg == "agy-companion" and field == "dist-tags.latest":
                                val = stale_latest if state["published"] else "0.2.0"
                                return npub.CmdResult(0, f"{val}\n", "")
                            if pkg_arg == "agy-companion@0.2.1" and field == "version":
                                return (
                                    npub.CmdResult(0, "0.2.1\n", "")
                                    if state["published"]
                                    else npub.CmdResult(1, "", "E404")
                                )
                            if pkg_arg == "agy-companion@0.2.1" and field == "dist.tarball":
                                return npub.CmdResult(0, "http://127.0.0.1:4873/m.tgz\n", "")
                            if pkg_arg.startswith("@agy-companion/") and field == "dist.tarball":
                                return npub.CmdResult(0, "http://127.0.0.1:4873/p.tgz\n", "")
                            return npub.CmdResult(0, "0.2.1\n", "")
                        raise AssertionError(argv)

                    out = io.StringIO()
                    rc = npub.publish_meta(
                        pkg_dir=pkg_dir,
                        version="0.2.1",
                        registry="http://127.0.0.1:4873",
                        env={},
                        run_cmd=fake_run,
                        http_head=lambda _u, _t: 200,
                        clock=clock.time,
                        sleep=clock.sleep,
                        stream=out,
                    )
                    self.assertEqual(rc, 1)
                    self._assert_no_dist_tag_cmds(cmds)
                    self.assertIn(
                        f"::error::agy-companion latest is {stale_latest}, expected 0.2.1 after publish.",
                        out.getvalue(),
                    )
                    self.assertNotIn("a newer release owns it", out.getvalue())
                    publish_cmds = [c for c in cmds if c[:2] == ["npm", "publish"]]
                    self.assertEqual(len(publish_cmds), 1)
                    self.assertNotIn("--tag", publish_cmds[0])
                    self.assertIn("--registry=http://127.0.0.1:4873/", publish_cmds[0])


class CliSmokeTests(unittest.TestCase):
    def test_cli_stage_meta_and_check_npm_version_help(self) -> None:
        script = SCRIPTS_DIR / "npm_publish.py"
        proc = subprocess.run(
            [sys.executable, "-B", str(script), "--help"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, msg=proc.stderr)
        self.assertIn("publish-platform", proc.stdout)
        self.assertIn("publish-meta", proc.stdout)


if __name__ == "__main__":
    unittest.main()
