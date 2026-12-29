"""P4, P5a, and Rings 1-3a (agy CLI, live Sidecar CDP UI, and Desktop LS session smoke)."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any

from e2e.cdp_smoke import ChromeBrowser, find_chrome_binary
from e2e.live.probes import _http_req
from e2e.live.sandbox import SECRET_PREFIXES, LiveSandbox


def run_p4_thought_sig_heal(sandbox: LiveSandbox) -> dict[str, Any]:
    """Send a 2-turn request with an invalid/foreign thoughtSignature to Gemini to prove 400 heal."""
    if "gemini" not in sandbox.configured_providers:
        return {
            "case_id": "P4-THOUGHT-SIG-HEAL",
            "provider": "gemini",
            "adapter": "GeminiProvider",
            "model": "gemini--gemini-3.8-flash",
            "effort": None,
            "status": "SKIPPED_UNCONFIGURED",
            "http_status": 0,
            "retried": False,
            "latency_ms": 0,
            "usage_recorded": {},
            "checks": {},
            "error_category": "unconfigured",
        }

    t0 = time.monotonic()
    body = {
        "contents": [
            {"role": "user", "parts": [{"text": "Call get_status."}]},
            {
                "role": "model",
                "parts": [
                    {
                        "functionCall": {"name": "get_status", "args": {"target": "proxy"}},
                        "thoughtSignature": "agyc:codex:v1:invalid-foreign",
                    }
                ],
            },
            {
                "role": "user",
                "parts": [
                    {"functionResponse": {"name": "get_status", "response": {"status": "healthy"}}},
                    {"text": "Reply with OK."},
                ],
            },
        ],
        "generationConfig": {"maxOutputTokens": 32, "temperature": 0},
    }
    st, _, raw = _http_req(
        f"{sandbox.proxy_base_url}/v1beta/models/gemini--gemini-3.8-flash:generateContent",
        method="POST",
        headers={"Content-Type": "application/json"},
        body=body,
        timeout=45.0,
    )
    ok = st == 200 and "candidates" in raw
    return {
        "case_id": "P4-THOUGHT-SIG-HEAL",
        "provider": "gemini",
        "adapter": "GeminiProvider",
        "model": "gemini--gemini-3.8-flash",
        "effort": None,
        "status": "PASS" if ok else "FAIL",
        "http_status": st,
        "retried": False,
        "latency_ms": int((time.monotonic() - t0) * 1000),
        "usage_recorded": {},
        "checks": {"thought_sig_healed_200": ok},
        "error_category": None if ok else f"http_{st}",
    }


def run_p5a_catalog_hybrid(sandbox: LiveSandbox) -> dict[str, Any]:
    """Verify `models --json` emits canonical routing slugs and zero leaked secrets."""
    t0 = time.monotonic()
    proc = subprocess.run(
        [str(sandbox.binary), "models", "--port", str(sandbox.proxy_port), "--json"],
        env=sandbox.env,
        capture_output=True,
        text=True,
        timeout=20,
        check=False,
    )
    leaked = any(p in proc.stdout for p in SECRET_PREFIXES)
    ok = proc.returncode == 0 and not leaked
    slugs: list[str] = []
    if ok:
        try:
            data = json.loads(proc.stdout)
            items = (data.get("customModelsConfig") or {}).get("customModels") or []
            slugs = [str(m.get("modelName", "")).rsplit("/models/", 1)[-1] for m in items]
            if "gemini" in sandbox.configured_providers:
                ok = ok and any(s.startswith("gemini--") for s in slugs)
            if "ollama" in sandbox.configured_providers:
                ok = ok and any(s.startswith("ollama--") for s in slugs)
            if "openrouter" in sandbox.configured_providers:
                ok = ok and any(s.startswith("or--") for s in slugs)
            if "opencode-go" in sandbox.configured_providers:
                ok = ok and any(s.startswith("ocgo--") for s in slugs)
        except Exception:
            ok = False

    return {
        "case_id": "P5A-MODELS-JSON",
        "provider": "cli",
        "adapter": "ModelsCommand",
        "model": f"{len(slugs)}_slugs",
        "effort": None,
        "status": "PASS" if ok else "FAIL",
        "http_status": 200 if proc.returncode == 0 else 500,
        "retried": False,
        "latency_ms": int((time.monotonic() - t0) * 1000),
        "usage_recorded": {},
        "checks": {"canonical_slugs_present": ok, "zero_secret_leaks": not leaked},
        "error_category": None if ok else "models_json_invalid",
    }


def run_ring1_agy_cli(
    sandbox: LiveSandbox,
    *,
    timeout_s: float = 60.0,
    auth_timeout_s: float = 10.0,
) -> dict[str, Any]:
    """Run headless `agy -p` against the isolated sandbox proxy if `agy` is installed and signed in."""
    t0 = time.monotonic()

    def _result(
        status: str,
        http_status: int,
        checks: dict[str, bool],
        error_category: str | None,
    ) -> dict[str, Any]:
        return {
            "case_id": "RING1-AGY-CLI",
            "provider": "agy-cli",
            "adapter": "AgyCli",
            "model": "default",
            "effort": None,
            "status": status,
            "http_status": http_status,
            "retried": False,
            "latency_ms": 0 if error_category == "agy_cli_missing" else int((time.monotonic() - t0) * 1000),
            "usage_recorded": {},
            "checks": checks,
            "error_category": error_category,
        }

    path_env = sandbox.env.get("PATH")
    agy_bin = shutil.which("agy", path=path_env) if path_env else shutil.which("agy")
    if not agy_bin:
        return _result("SKIPPED_UNCONFIGURED", 0, {}, "agy_cli_missing")

    env = dict(sandbox.env)
    env["GOOGLE_GEMINI_BASE_URL"] = sandbox.proxy_base_url
    env["GEMINI_API_KEY"] = "agy-companion-local"

    # Check auth non-interactively first: in an empty sandbox HOME, `agy -p`
    # triggers a browser OAuth login popup and blocks waiting for callback.
    try:
        auth_proc = subprocess.run(
            [agy_bin, "login", "--status"],
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=auth_timeout_s,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return _result(
            "FAIL",
            504,
            {"agy_cli_authenticated": False, "agy_cli_ok": False, "timed_out": True},
            "agy_cli_timeout",
        )

    if auth_proc.returncode != 0:
        return _result(
            "SKIPPED_UNCONFIGURED",
            0,
            {"agy_cli_authenticated": False},
            "agy_cli_unauthenticated",
        )

    try:
        proc = subprocess.run(
            [agy_bin, "-p", "Reply with OK"],
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout_s,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return _result(
            "FAIL",
            504,
            {"agy_cli_authenticated": True, "agy_cli_ok": False, "timed_out": True},
            "agy_cli_timeout",
        )

    ok = proc.returncode == 0 and bool(proc.stdout.strip())
    return _result(
        "PASS" if ok else "FAIL",
        200 if ok else 500,
        {"agy_cli_authenticated": True, "agy_cli_ok": ok},
        None if ok else "agy_cli_failed",
    )


def run_ring2_ui_live_smoke(sandbox: LiveSandbox) -> dict[str, Any]:
    """Open live sandbox Sidecar Web UI in headless Chrome CDP and verify clean render."""
    chrome_bin = find_chrome_binary()
    if not chrome_bin:
        return {
            "case_id": "RING2-UI-LIVE-CDP",
            "provider": "sidecar-ui",
            "adapter": "SidecarWebUi",
            "model": "live_cdp",
            "effort": None,
            "status": "SKIPPED_UNCONFIGURED",
            "http_status": 0,
            "retried": False,
            "latency_ms": 0,
            "usage_recorded": {},
            "checks": {},
            "error_category": "chrome_missing",
        }

    t0 = time.monotonic()
    ok = False
    err_cat: str | None = None
    with tempfile.TemporaryDirectory(prefix="agyc-live-cdp-") as tmp_dir:
        browser = ChromeBrowser(chrome_bin, Path(tmp_dir))
        try:
            browser.start()
            cdp = browser.open_page_client(timeout=15.0)
            cdp.call("Page.enable")
            cdp.call("Runtime.enable")
            cdp.call("Page.navigate", {"url": f"{sandbox.ui_base_url}/?token={sandbox.ui_token}"})
            deadline = time.monotonic() + 10.0
            while time.monotonic() < deadline:
                ready = cdp.evaluate(
                    "Boolean(document.querySelector('#app') && document.body.innerText.trim().length > 20)"
                )
                if ready:
                    break
                time.sleep(0.25)
            has_content = bool(
                cdp.evaluate(
                    "Boolean(document.querySelector('#app') && document.body.innerText.trim().length > 20)"
                )
            )
            no_secret_leak = not bool(
                cdp.evaluate(
                    "/(AIza|sk-or-|Bearer )/.test(document.body.innerText)"
                )
            )
            ok = has_content and no_secret_leak
            if not ok:
                err_cat = "ui_render_or_secret_check_failed"
        except Exception:
            ok = False
            err_cat = "cdp_error"
        finally:
            browser.stop()

    return {
        "case_id": "RING2-UI-LIVE-CDP",
        "provider": "sidecar-ui",
        "adapter": "SidecarWebUi",
        "model": "live_cdp",
        "effort": None,
        "status": "PASS" if ok else "FAIL",
        "http_status": 200 if ok else 500,
        "retried": False,
        "latency_ms": int((time.monotonic() - t0) * 1000),
        "usage_recorded": {},
        "checks": {"live_ui_rendered": ok},
        "error_category": err_cat,
    }


def _read_live_proxy_port(host_config_dir: Path) -> int | None:
    cfg_path = host_config_dir / "config.json"
    if not cfg_path.is_file():
        return None
    try:
        cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
        port = (cfg.get("proxy") or {}).get("port")
        return int(port) if isinstance(port, int) and port > 0 else None
    except Exception:
        return None


def _read_total_proxy_requests(proxy_port: int | None) -> int | None:
    if proxy_port is None:
        return None
    st, _, raw = _http_req(f"http://127.0.0.1:{proxy_port}/api/stats", timeout=5.0)
    if st != 200:
        return None
    try:
        return int((json.loads(raw).get("usage") or {}).get("requests", 0) or 0)
    except Exception:
        return None


def run_ring3a_desktop_smoke(
    host_config_dir: Path,
    *,
    models: list[str] | None = None,
    ls_address: str | None = None,
    csrf_token: str | None = None,
    proxy_port_override: int | None = None,
) -> list[dict[str, Any]]:
    """Run small representative CreateConversation smoke against Antigravity LS and clean up."""
    addr = ls_address if ls_address is not None else os.environ.get("ANTIGRAVITY_LS_ADDRESS", "").strip()
    csrf = csrf_token if csrf_token is not None else os.environ.get("ANTIGRAVITY_CSRF_TOKEN", "").strip()
    if not addr or not csrf:
        return [
            {
                "case_id": "RING3A-DESKTOP-SMOKE",
                "provider": "antigravity-ls",
                "adapter": "ConversationService",
                "model": "none",
                "effort": None,
                "status": "SKIPPED_UNCONFIGURED",
                "http_status": 0,
                "retried": False,
                "latency_ms": 0,
                "usage_recorded": {},
                "checks": {},
                "error_category": "ls_env_missing",
            }
        ]

    ls_headers = {
        "Content-Type": "application/json",
        "Connect-Protocol-Version": "1",
        "x-antigravity-csrf-token": csrf,
    }

    st_avail, _, raw_avail = _http_req(
        f"http://{addr}/exa.language_server_pb.LanguageServerService/GetAvailableModels",
        method="POST",
        headers=ls_headers,
        body={},
        timeout=10.0,
    )
    if st_avail != 200:
        return [
            {
                "case_id": "RING3A-DESKTOP-SMOKE",
                "provider": "antigravity-ls",
                "adapter": "LanguageServerService",
                "model": "GetAvailableModels",
                "effort": None,
                "status": "FAIL",
                "http_status": st_avail,
                "retried": False,
                "latency_ms": 0,
                "usage_recorded": {},
                "checks": {"ls_catalog_ok": False},
                "error_category": f"http_{st_avail}",
            }
        ]

    avail_map = ((json.loads(raw_avail).get("response") or {}).get("models") or {})
    companion_keys = [k for k in avail_map if str(k).startswith("companion/")]
    if not companion_keys:
        return [
            {
                "case_id": "RING3A-DESKTOP-SMOKE",
                "provider": "antigravity-ls",
                "adapter": "LanguageServerService",
                "model": "GetAvailableModels",
                "effort": None,
                "status": "FAIL",
                "http_status": 200,
                "retried": False,
                "latency_ms": 0,
                "usage_recorded": {},
                "checks": {"companion_models_injected": False},
                "error_category": "no_companion_models_in_ls",
            }
        ]

    if models:
        selected = [m for m in models if m in avail_map]
        if not selected:
            selected = [models[0]]
    else:
        preferred = ("companion/gemma4:31b-off", "companion/gemini-4-neon-low")
        pick = next((m for m in preferred if m in avail_map), companion_keys[0])
        selected = [pick]

    live_port = proxy_port_override if proxy_port_override is not None else _read_live_proxy_port(host_config_dir)
    project_id = os.environ.get("ANTIGRAVITY_PROJECT_ID", "").strip()
    results: list[dict[str, Any]] = []

    for idx, model_key in enumerate(selected[:3], start=1):
        t0 = time.monotonic()
        before_reqs = _read_total_proxy_requests(live_port)
        payload: dict[str, Any] = {
            "title": "Live E2E Desktop Smoke",
            "model": model_key,
            "prompt": [
                {
                    "text": (
                        "Read line 1 of Cargo.toml using read_file and reply with it in <=10 words."
                    )
                }
            ],
        }
        if project_id:
            payload["projectId"] = project_id

        st_c, _, raw_c = _http_req(
            f"http://{addr}/product.v1.ConversationService/CreateConversation",
            method="POST",
            headers=ls_headers,
            body=payload,
            timeout=15.0,
        )
        cid: str | None = None
        completed = False
        deleted = False
        stats_incremented = True
        try:
            if st_c == 200:
                cid = (json.loads(raw_c).get("conversation") or {}).get("id")
                if cid:
                    deadline = time.monotonic() + 45.0
                    while time.monotonic() < deadline:
                        st_g, _, raw_g = _http_req(
                            f"http://{addr}/product.v1.ConversationService/GetConversation",
                            method="POST",
                            headers=ls_headers,
                            body={"conversationId": cid},
                            timeout=10.0,
                        )
                        if st_g == 200:
                            state = json.loads(raw_g).get("state") or {}
                            if state.get("runState") == "RUN_STATE_IDLE":
                                completed = True
                                break
                        time.sleep(1.0)
                    after_reqs = _read_total_proxy_requests(live_port)
                    if before_reqs is not None and after_reqs is not None:
                        stats_incremented = after_reqs > before_reqs
        finally:
            if cid:
                st_d, _, _ = _http_req(
                    f"http://{addr}/product.v1.ConversationService/DeleteConversation",
                    method="POST",
                    headers=ls_headers,
                    body={"conversationId": cid},
                    timeout=10.0,
                )
                deleted = st_d == 200

        ok = st_c == 200 and completed and deleted and stats_incremented
        results.append(
            {
                "case_id": f"RING3A-DESKTOP-{idx}",
                "provider": "antigravity-ls",
                "adapter": "ConversationService",
                "model": model_key,
                "effort": None,
                "status": "PASS" if ok else "FAIL",
                "http_status": st_c,
                "retried": False,
                "latency_ms": int((time.monotonic() - t0) * 1000),
                "usage_recorded": {},
                "checks": {
                    "created": st_c == 200,
                    "completed_idle": completed,
                    "stats_incremented": stats_incremented,
                    "deleted_cleanup": deleted,
                },
                "error_category": None if ok else "desktop_smoke_failed",
            }
        )

    return results
