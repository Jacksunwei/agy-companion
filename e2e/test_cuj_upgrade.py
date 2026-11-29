"""Opt-in upgrade reminder & install-channel opaque-box CUJs (`--suite cuj`).

Exercises real CLI + Sidecar Web UI update lifecycle contracts strictly over
loopback (zero live internet calls):
1. `install --channel npx|uvx` persistence + `doctor --json` offline `update_status`.
2. Sidecar `/_api/check_update`, `/_api/get_update_status`, and `/_api/get_settings`
   resolving newer versions from loopback mock npm and PyPI registries.
"""

from __future__ import annotations

import json
import time
from typing import Any

from harness import E2ETestCase, run_cli
from mock_gemini import CapturedRequest, JsonAction


class TestCujUpgrade(E2ETestCase):
    SUITE = "cuj"
    FEATURE = "UPGRADE"

    def test_cuj_install_channel_persistence_and_doctor_offline_update_status(self) -> None:
        """`install --channel npx|uvx` persists channel and `doctor --json` reports offline `update_status`."""
        env = self.make_env()
        env.write_config(env.make_config_dict())
        binary = self.require_binary()
        proc_env = env.build_env()

        for channel in ("npx", "uvx"):
            install_res = run_cli(
                [str(binary), "install", "--no-launcher-hook", "--channel", channel],
                env=proc_env,
            )
            self.assertEqual(
                install_res.returncode,
                0,
                f"install --channel {channel} failed: {install_res.stderr}",
            )

            doctor_res = run_cli(
                [str(binary), "doctor", "--json", "--config", str(env.config_path)],
                env=proc_env,
            )
            self.assertIn(
                doctor_res.returncode,
                (0, 1),
                f"doctor --json unexpected exit {doctor_res.returncode}: {doctor_res.stderr}",
            )
            payload: dict[str, Any] = json.loads(doctor_res.stdout)
            checks = payload.get("checks")
            self.assertIsInstance(checks, list, f"doctor --json missing checks: {payload}")
            update_check = next(
                (c for c in checks if isinstance(c, dict) and c.get("name") == "update_status"),
                None,
            )
            self.assertIsNotNone(
                update_check,
                f"doctor --json missing update_status check: {checks}",
            )
            assert update_check is not None
            self.assertEqual(update_check.get("critical"), False)
            self.assertIn(f"channel: {channel}", str(update_check.get("message", "")))

    def test_cuj_sidecar_update_check_and_status_from_loopback_registries(self) -> None:
        """Sidecar `/_api/check_update`, `/_api/get_update_status`, and `/_api/get_settings` reflect loopback mock npm/PyPI registries."""
        mock = self.start_mock_gemini()

        def _registry_handler(req: CapturedRequest) -> JsonAction:
            if req.path == "/npm/latest":
                return JsonAction(200, {"version": "99.0.0"})
            if req.path == "/pypi/json":
                return JsonAction(200, {"info": {"version": "99.1.0"}})
            return JsonAction(404, {"error": f"unexpected path {req.path}"})

        mock.set_handler(_registry_handler)
        binary = self.require_binary()

        cases = (
            ("npx", "99.0.0", "npx -y agy-companion@latest install"),
            ("uvx", "99.1.0", "uvx --refresh agy-companion install"),
        )
        for channel, expected_latest, expected_cmd in cases:
            env = self.make_env()
            env.write_config(env.make_config_dict())
            install_res = run_cli(
                [str(binary), "install", "--no-launcher-hook", "--channel", channel],
                env=env.build_env(),
            )
            self.assertEqual(
                install_res.returncode,
                0,
                f"install --channel {channel} failed: {install_res.stderr}",
            )

            extra_env: dict[str, str | None] = {
                "AGY_COMPANION_NO_UPDATE_CHECK": "0",
                "CI": "0",
                "AGY_COMPANION_TEST_NPM_REGISTRY_URL": f"{mock.base_url}/npm/latest",
                "AGY_COMPANION_TEST_PYPI_REGISTRY_URL": f"{mock.base_url}/pypi/json",
            }
            sidecar = self.start_sidecar_ui(env, extra_env=extra_env)

            checked = sidecar.call_tool("check_update", {})["structuredContent"]
            self.assertEqual(checked["state"], "available", f"unexpected check_update: {checked}")
            self.assertEqual(checked["channel"], channel)
            self.assertEqual(checked["latest_version"], expected_latest)
            self.assertEqual(checked["fallback_command"], expected_cmd)
            self.assertIsNotNone(checked.get("checked_at_ms"))

            status = sidecar.call_tool("get_update_status", {})["structuredContent"]
            self.assertEqual(status["state"], "available")
            self.assertEqual(status["channel"], channel)
            self.assertEqual(status["latest_version"], expected_latest)

            settings = sidecar.call_tool("get_settings", {})["structuredContent"]
            snap_update = settings.get("update")
            self.assertIsInstance(snap_update, dict, f"get_settings missing update: {settings}")
            self.assertEqual(snap_update["state"], "available")
            self.assertEqual(snap_update["channel"], channel)
            self.assertEqual(snap_update["latest_version"], expected_latest)
            sidecar.close()

    def test_cuj_stale_cache_wake_nudge_and_live_auto_check_opt_out(self) -> None:
        """Stale update-state.json -> wake nudge discovers vNext -> save_settings {check_for_updates: false} disables auto-checks while manual check_update still works."""
        mock = self.start_mock_gemini()
        served_version = {"v": "99.2.0"}

        def _registry_handler(req: CapturedRequest) -> JsonAction:
            if req.path == "/npm/latest":
                return JsonAction(
                    200,
                    {"version": served_version["v"]},
                    headers={"ETag": f'"v-{served_version["v"]}"'},
                )
            return JsonAction(404, {"error": f"unexpected path {req.path}"})

        mock.set_handler(_registry_handler)
        binary = self.require_binary()
        env = self.make_env()
        env.write_config(env.make_config_dict())

        # Seed a stale v2 update-state.json (checked 3h ago, past due) on npx channel
        now_ms = int(time.time() * 1000)
        stale_state = {
            "schema_version": 2,
            "install_channel": "npx",
            "checked_at_ms": now_ms - 3 * 3_600_000,
            "next_due_at_ms": now_ms - 2 * 3_600_000,
            "latest_version": "0.0.1",
        }
        state_path = env.data_dir / "update-state.json"
        state_path.write_text(json.dumps(stale_state) + "\n", encoding="utf-8")

        extra_env: dict[str, str | None] = {
            "AGY_COMPANION_NO_UPDATE_CHECK": "0",
            "CI": "0",
            "AGY_COMPANION_TEST_NPM_REGISTRY_URL": f"{mock.base_url}/npm/latest",
        }
        sidecar = self.start_sidecar_ui(env, extra_env=extra_env)
        try:
            # 1. Explicit wake nudge on get_settings triggers background refresh for stale cache
            sidecar.call_tool("get_settings", {"wake": True, "online": True})

            deadline = time.monotonic() + 8.0
            discovered: dict[str, Any] = {}
            while time.monotonic() < deadline:
                discovered = sidecar.call_tool("get_update_status", {})["structuredContent"]
                if discovered.get("latest_version") == "99.2.0":
                    break
                time.sleep(0.1)

            self.assertEqual(
                discovered.get("latest_version"),
                "99.2.0",
                f"wake nudge did not discover 99.2.0 within 8s: {discovered}",
            )
            self.assertEqual(discovered.get("state"), "available")
            self.assertEqual(discovered.get("auto_check_enabled"), True)
            self.assertEqual(discovered.get("auto_check_disabled_by_env"), False)

            # 2. Live Settings -> Advanced opt-out via save_settings { check_for_updates: false }
            saved = sidecar.call_tool("save_settings", {"check_for_updates": False})["structuredContent"]
            self.assertEqual(saved["config"].get("check_for_updates"), False)
            saved_update = saved.get("update")
            self.assertIsInstance(saved_update, dict)
            self.assertEqual(saved_update["auto_check_enabled"], False)
            self.assertEqual(saved_update["auto_check_disabled_by_env"], False)
            self.assertEqual(saved_update["state"], "available")

            # 3. Manual check_update STILL works when auto-check is turned off in Settings
            served_version["v"] = "99.3.0"
            manual = sidecar.call_tool("check_update", {})["structuredContent"]
            self.assertEqual(manual.get("state"), "available")
            self.assertEqual(manual.get("latest_version"), "99.3.0")
            self.assertEqual(manual.get("auto_check_enabled"), False)
            self.assertEqual(manual.get("auto_check_disabled_by_env"), False)
        finally:
            sidecar.close()

        # 4. Offline doctor --json reports cached 99.3.0 update cleanly
        doctor_res = run_cli(
            [str(binary), "doctor", "--json", "--config", str(env.config_path)],
            env=env.build_env(),
        )
        self.assertIn(
            doctor_res.returncode,
            (0, 1),
            f"doctor --json unexpected exit {doctor_res.returncode}: {doctor_res.stderr}",
        )
        doc_payload: dict[str, Any] = json.loads(doctor_res.stdout)
        update_check = next(
            (c for c in doc_payload.get("checks", []) if isinstance(c, dict) and c.get("name") == "update_status"),
            None,
        )
        self.assertIsNotNone(update_check, f"doctor --json missing update_status: {doc_payload}")
        assert update_check is not None
        self.assertEqual(update_check.get("critical"), False)
        self.assertIn("99.3.0", str(update_check.get("message", "")))
