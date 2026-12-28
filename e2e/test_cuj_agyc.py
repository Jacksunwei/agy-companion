"""Option B `agyc` CLI launcher end-to-end opaque-box CUJ (`--suite cuj`).

Exercises the real compiled `agy-companion` binary across:
1. `install` creating `~/.local/bin/agyc` (Unix symlink) / `agyc.exe` (Windows hardlink)
   pointing to the managed binary without mutating `.bashrc` or `.zshrc`.
2. Executing `agyc` end-to-end against the shared loopback proxy (`CLOUD_CODE_URL`,
   `GOOGLE_GEMINI_BASE_URL`, `AGY_COMPANION_PARENT_HYBRID_ACTIVE`, live `/health` probe
   from mock `agy`, and `Skip` fast-path `--version`).
3. `uninstall` ownership verification: removing the owned `agyc` launcher on clean
   uninstall while preserving a foreign `agyc` entry untouched.
"""

from __future__ import annotations

import json
import os
import stat
import sys
from pathlib import Path
from typing import Any

from harness import (
    E2ETestCase,
    find_free_port,
    http_raw_request,
    run_cli,
)


def _write_mock_agy(mock_dir: Path, dump_path: Path) -> Path:
    """Create a cross-platform mock `agy` executable that records argv/env and probes /health."""
    mock_dir.mkdir(parents=True, exist_ok=True)
    helper_py = mock_dir / "_mock_agy_impl.py"
    helper_py.write_text(
        (
            "import json, os, sys, urllib.request\n"
            "health_status = None\n"
            "cc_url = os.environ.get('CLOUD_CODE_URL', '')\n"
            "if cc_url:\n"
            "    with urllib.request.urlopen(cc_url + '/health', timeout=3.0) as resp:\n"
            "        health_status = resp.status\n"
            "payload = {\n"
            "    'argv': sys.argv[1:],\n"
            "    'health_status': health_status,\n"
            "    'env': {\n"
            "        k: os.environ.get(k)\n"
            "        for k in (\n"
            "            'CLOUD_CODE_URL',\n"
            "            'GOOGLE_GEMINI_BASE_URL',\n"
            "            'GEMINI_API_KEY',\n"
            "            'AGY_COMPANION_PARENT_HYBRID_ACTIVE',\n"
            "            'JETSKI_MCP_ENV_RESTORE_PREFIX',\n"
            "            'JETSKI_MCP_ENV_RESTORE_VARS',\n"
            "        )\n"
            "    },\n"
            "}\n"
            f"with open({str(dump_path)!r}, 'w', encoding='utf-8') as f:\n"
            "    json.dump(payload, f)\n"
            "print('MOCK_AGY_OK:' + ' '.join(sys.argv[1:]))\n"
        ),
        encoding="utf-8",
    )

    if os.name == "nt":
        agy_bin = mock_dir / "agy.cmd"
        agy_bin.write_text(
            f'@echo off\r\n"{sys.executable}" "{helper_py}" %*\r\n',
            encoding="utf-8",
        )
    else:
        agy_bin = mock_dir / "agy"
        agy_bin.write_text(
            f'#!/bin/sh\nexec "{sys.executable}" "{helper_py}" "$@"\n',
            encoding="utf-8",
        )
        os.chmod(agy_bin, 0o755)
    return agy_bin


class TestCujAgyc(E2ETestCase):
    SUITE = "cuj"
    FEATURE = "AGYC_LAUNCHER"

    def test_cuj_agyc_install_launch_shared_proxy_and_ownership_uninstall(self) -> None:
        """install creates owned agyc without RC edits, agyc routes through shared proxy, and uninstall respects ownership."""
        binary = self.require_binary()
        env = self.make_env()
        self.register_pidfile_cleanup(env=env)

        port = find_free_port()
        cfg = env.write_config(env.make_config_dict(listen_port=port))
        env.write_gemini_auth("AIzaSyAgycE2EKey0001", config_path=cfg)

        plugins_dir = env.home_dir / ".gemini" / "config" / "plugins"
        bashrc = env.home_dir / ".bashrc"
        zshrc = env.home_dir / ".zshrc"
        bashrc_sentinel = "# user bashrc sentinel\n"
        zshrc_sentinel = "# user zshrc sentinel\n"
        bashrc.write_text(bashrc_sentinel, encoding="utf-8")
        zshrc.write_text(zshrc_sentinel, encoding="utf-8")

        base_env = env.build_env(extra={"AGY_COMPANION_CONFIG": str(cfg)})

        # 1. `install` creates `agyc` launcher and starts shared proxy without mutating .bashrc/.zshrc.
        r_inst = run_cli(
            [
                str(binary),
                "install",
                "--config",
                str(cfg),
                "--plugins-dir",
                str(plugins_dir),
                "--no-launcher-hook",
                "--json",
            ],
            env=base_env,
        )
        self.assertEqual(r_inst.returncode, 0, f"{r_inst.stdout}\n{r_inst.stderr}")
        inst_report: dict[str, Any] = r_inst.json_stdout()
        self.assertIs(inst_report.get("ok"), True, inst_report)
        agyc_raw = inst_report.get("agyc_launcher")
        self.assertTrue(agyc_raw, f"expected agyc_launcher in install report: {inst_report}")
        agyc_path = Path(str(agyc_raw))
        stable_bin = Path(str(inst_report["binary_path"]))
        self.assertTrue(agyc_path.exists(), f"missing agyc launcher at {agyc_path}")
        if os.name != "nt":
            self.assertEqual(agyc_path, env.home_dir / ".local" / "bin" / "agyc")
            self.assertTrue(agyc_path.is_symlink())
            self.assertEqual(agyc_path.resolve(), stable_bin.resolve())

        self.assertEqual(bashrc.read_text(encoding="utf-8"), bashrc_sentinel)
        self.assertEqual(zshrc.read_text(encoding="utf-8"), zshrc_sentinel)

        # Shared proxy should already be healthy on `port`.
        h_resp = http_raw_request("127.0.0.1", port, "GET", "/health", timeout=2.0)
        self.assertEqual(h_resp.status, 200, h_resp.text)
        pid_before = json.loads((env.data_dir / "proxy.pid").read_text(encoding="utf-8"))["pid"]

        # 2. Execute `agyc` end-to-end against mock `agy` and the shared proxy.
        mock_dir = env.root / "mock_bin"
        dump_path = env.root / "mock_agy_dump.json"
        _write_mock_agy(mock_dir, dump_path)

        agyc_env = env.build_env(
            extra={
                "AGY_COMPANION_CONFIG": str(cfg),
                "PATH": f"{agyc_path.parent}{os.pathsep}{mock_dir}{os.pathsep}{base_env.get('PATH', '')}",
            }
        )

        # Skip fast-path (`--version`) forwards directly without starting/restarting proxy.
        r_ver = run_cli([str(agyc_path), "--version"], env=agyc_env)
        self.assertEqual(r_ver.returncode, 0, r_ver.stderr)
        self.assertEqual(r_ver.stdout.strip(), "MOCK_AGY_OK:--version")
        ver_dump = json.loads(dump_path.read_text(encoding="utf-8"))
        self.assertEqual(ver_dump["argv"], ["--version"])
        self.assertIsNone(ver_dump["env"]["CLOUD_CODE_URL"])

        # Hybrid Mode turn (`--hub -p smoke`) injects proxy env, shares existing proxy PID, and reaches /health.
        dump_path.unlink()
        r_hub = run_cli([str(agyc_path), "--hub", "-p", "smoke"], env=agyc_env)
        self.assertEqual(r_hub.returncode, 0, f"{r_hub.stdout}\n{r_hub.stderr}")
        self.assertEqual(r_hub.stdout.strip(), "MOCK_AGY_OK:--hub -p smoke")
        hub_dump = json.loads(dump_path.read_text(encoding="utf-8"))
        self.assertEqual(hub_dump["argv"], ["--hub", "-p", "smoke"])
        self.assertEqual(hub_dump["health_status"], 200)
        self.assertEqual(hub_dump["env"]["CLOUD_CODE_URL"], f"http://127.0.0.1:{port}")
        self.assertEqual(hub_dump["env"]["GOOGLE_GEMINI_BASE_URL"], f"http://127.0.0.1:{port}")
        self.assertEqual(hub_dump["env"]["AGY_COMPANION_PARENT_HYBRID_ACTIVE"], "1")
        self.assertTrue(hub_dump["env"]["JETSKI_MCP_ENV_RESTORE_PREFIX"])
        self.assertIn("CLOUD_CODE_URL", hub_dump["env"]["JETSKI_MCP_ENV_RESTORE_VARS"] or "")
        pid_after = json.loads((env.data_dir / "proxy.pid").read_text(encoding="utf-8"))["pid"]
        self.assertEqual(pid_before, pid_after, "agyc must reuse the shared proxy daemon")

        # 3. `uninstall --dry-run` reports removal without deleting; real `uninstall` removes owned `agyc`.
        r_dry = run_cli(
            [
                str(binary),
                "uninstall",
                "--config",
                str(cfg),
                "--plugins-dir",
                str(plugins_dir),
                "--dry-run",
                "--json",
            ],
            env=base_env,
        )
        self.assertEqual(r_dry.returncode, 0, r_dry.stderr)
        self.assertIs(r_dry.json_stdout().get("agyc_launcher_removed"), True)
        self.assertTrue(agyc_path.exists() or agyc_path.is_symlink())

        r_un = run_cli(
            [
                str(binary),
                "uninstall",
                "--config",
                str(cfg),
                "--plugins-dir",
                str(plugins_dir),
                "--json",
            ],
            env=base_env,
        )
        self.assertEqual(r_un.returncode, 0, r_un.stderr)
        un_report = r_un.json_stdout()
        self.assertIs(un_report.get("agyc_launcher_removed"), True, un_report)
        self.assertIs(un_report.get("binary_removed"), True, un_report)
        self.assertFalse(agyc_path.exists() or agyc_path.is_symlink())

        # 4. Ownership guard: foreign `agyc` entry is never clobbered by install or deleted by uninstall.
        foreign_target = env.root / "foreign-agyc"
        foreign_target.write_text("#!/bin/sh\necho foreign\n", encoding="utf-8")
        if os.name == "nt":
            agyc_path.parent.mkdir(parents=True, exist_ok=True)
            agyc_path.write_bytes(b"foreign-agyc-binary")
        else:
            agyc_path.parent.mkdir(parents=True, exist_ok=True)
            os.symlink(foreign_target, agyc_path)
            self.assertEqual(stat.S_IMODE(os.lstat(bashrc).st_mode) & 0o777, 0o644)

        r_inst2 = run_cli(
            [
                str(binary),
                "install",
                "--config",
                str(cfg),
                "--plugins-dir",
                str(plugins_dir),
                "--no-launcher-hook",
                "--no-start-proxy",
                "--json",
            ],
            env=base_env,
        )
        self.assertEqual(r_inst2.returncode, 0, r_inst2.stderr)
        self.assertIsNone(r_inst2.json_stdout().get("agyc_launcher"))

        r_un2 = run_cli(
            [
                str(binary),
                "uninstall",
                "--config",
                str(cfg),
                "--plugins-dir",
                str(plugins_dir),
                "--json",
            ],
            env=base_env,
        )
        self.assertEqual(r_un2.returncode, 0, r_un2.stderr)
        self.assertIs(r_un2.json_stdout().get("agyc_launcher_removed"), False)
        if os.name == "nt":
            self.assertEqual(agyc_path.read_bytes(), b"foreign-agyc-binary")
        else:
            self.assertTrue(agyc_path.is_symlink())
            self.assertEqual(os.readlink(agyc_path), str(foreign_target))

        self.assertEqual(bashrc.read_text(encoding="utf-8"), bashrc_sentinel)
        self.assertEqual(zshrc.read_text(encoding="utf-8"), zshrc_sentinel)
