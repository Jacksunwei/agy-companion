#!/usr/bin/env python3
"""Opt-in live E2E release gate runner for agy-companion (never run in offline CI)."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from e2e.harness import resolve_binary  # noqa: E402
from e2e.live.probes import (  # noqa: E402
    CANARY_TEXT,
    run_p0_preflight,
    run_p5_security_and_debug_exclusion,
    run_provider_wave,
    select_provider_targets,
    verify_usage_db_recording,
)
from e2e.live.report import build_scorecard, render_summary_markdown  # noqa: E402
from e2e.live.rings import (  # noqa: E402
    run_p4_thought_sig_heal,
    run_p5a_catalog_hybrid,
    run_ring1_agy_cli,
    run_ring2_ui_live_smoke,
    run_ring3a_desktop_smoke,
)
from e2e.live.sandbox import LiveSandbox, audit_c1_and_c4  # noqa: E402

ALL_PROVIDERS = ("gemini", "openai-codex", "ollama", "openrouter", "opencode-go")


def _probe_binary_version(binary: Path) -> str:
    proc = subprocess.run(
        [str(binary), "--version"],
        env={"PATH": os.environ.get("PATH", ""), "PYTHONDONTWRITEBYTECODE": "1"},
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    return proc.stdout.strip() or "unknown"


def _probe_git_sha() -> str:
    proc = subprocess.run(
        ["git", "rev-parse", "--short", "HEAD"],
        cwd=str(REPO_ROOT),
        env={"PATH": os.environ.get("PATH", "")},
        capture_output=True,
        text=True,
        timeout=5,
        check=False,
    )
    return proc.stdout.strip() or "unknown"


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run cost-aware live E2E release gate against configured subscriptions."
    )
    parser.add_argument(
        "--tier",
        choices=("lean", "standard", "full"),
        default="standard",
        help="Probe matrix tier (default: standard).",
    )
    parser.add_argument(
        "--provider",
        action="append",
        choices=ALL_PROVIDERS,
        help="Limit run to specific provider(s); repeatable.",
    )
    parser.add_argument(
        "--binary",
        help="Path to agy-companion executable (defaults to target/debug or PATH).",
    )
    parser.add_argument(
        "--out-dir",
        help="Directory for C1-scrubbed scorecard.json and summary.md.",
    )
    parser.add_argument(
        "--require-all-providers",
        action="store_true",
        help="Fail if any of the 5 providers is not configured locally.",
    )
    parser.add_argument(
        "--allow-free-only",
        action="store_true",
        help="Use :free models for OpenRouter instead of cheap paid micro-probes.",
    )
    parser.add_argument(
        "--with-agy-cli",
        action="store_true",
        help="Run Ring 1 headless `agy -p` smoke against sandbox proxy.",
    )
    parser.add_argument(
        "--with-ui-live-smoke",
        action="store_true",
        help="Run Ring 2 headless Chrome CDP smoke against live sandbox Sidecar UI.",
    )
    parser.add_argument(
        "--with-desktop-smoke",
        action="store_true",
        help="Run Ring 3a small representative CreateConversation smoke against live Antigravity LS.",
    )
    parser.add_argument(
        "--desktop-model",
        action="append",
        help="Specific companion/<id> model key for --with-desktop-smoke; repeatable.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print scorecard.json to stdout instead of summary.md.",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    binary = resolve_binary(args.binary, REPO_ROOT)
    bin_ver = _probe_binary_version(binary)
    git_sha = _probe_git_sha()
    provider_filter = set(args.provider) if args.provider else None

    started = time.monotonic()
    cases: list[dict] = []
    preflight_errors: list[str] = []
    warnings: list[str] = []
    c1_c4_findings: list[str] = []

    with LiveSandbox(binary=binary) as sandbox:
        if args.require_all_providers:
            missing = [p for p in ALL_PROVIDERS if p not in sandbox.configured_providers]
            if missing:
                preflight_errors.append(f"unconfigured providers: {', '.join(missing)}")

        catalogs, p0_errs, p0_warns = run_p0_preflight(sandbox)
        preflight_errors.extend(p0_errs)
        warnings.extend(p0_warns)

        targets = select_provider_targets(
            args.tier,
            catalogs,
            sandbox.configured_providers,
            provider_filter=provider_filter,
            allow_free_only=args.allow_free_only,
        )

        # Record skipped unconfigured providers explicitly when not filtered
        if not provider_filter:
            for prov in ALL_PROVIDERS:
                if prov not in sandbox.configured_providers:
                    cases.append(
                        {
                            "case_id": f"SKIP-{prov.upper()}",
                            "provider": prov,
                            "adapter": "none",
                            "model": "none",
                            "effort": None,
                            "status": "SKIPPED_UNCONFIGURED",
                            "http_status": 0,
                            "retried": False,
                            "latency_ms": 0,
                            "usage_recorded": {},
                            "checks": {},
                            "error_category": "unconfigured",
                        }
                    )

        if not preflight_errors:
            wave_cases = run_provider_wave(sandbox, targets)
            time.sleep(0.4)
            verify_usage_db_recording(sandbox, wave_cases)
            cases.extend(wave_cases)
            cases.extend(run_p5_security_and_debug_exclusion(sandbox))
            if args.tier in ("standard", "full"):
                if not provider_filter or "gemini" in provider_filter:
                    cases.append(run_p4_thought_sig_heal(sandbox))
                cases.append(run_p5a_catalog_hybrid(sandbox))
            if args.with_agy_cli:
                cases.append(run_ring1_agy_cli(sandbox))
            if args.with_ui_live_smoke:
                cases.append(run_ring2_ui_live_smoke(sandbox))
            if args.with_desktop_smoke:
                cases.extend(
                    run_ring3a_desktop_smoke(
                        sandbox.host_config_dir,
                        models=args.desktop_model,
                    )
                )

        duration_s = time.monotonic() - started
        prelim_scorecard = build_scorecard(
            binary_version=bin_ver,
            git_sha=git_sha,
            tier=args.tier,
            duration_s=duration_s,
            cases=cases,
            preflight_errors=preflight_errors,
            warnings=warnings,
            c1_c4_findings=[],
        )
        c1_c4_findings = audit_c1_and_c4(
            sandbox,
            scorecard_text=json.dumps(prelim_scorecard),
            prompt_canaries=(CANARY_TEXT, "Compute 17*23", "Summarize the status"),
        )

    scorecard = build_scorecard(
        binary_version=bin_ver,
        git_sha=git_sha,
        tier=args.tier,
        duration_s=time.monotonic() - started,
        cases=cases,
        preflight_errors=preflight_errors,
        warnings=warnings,
        c1_c4_findings=c1_c4_findings,
    )
    summary_md = render_summary_markdown(scorecard)

    out_dir = (
        Path(args.out_dir)
        if args.out_dir
        else Path(tempfile.gettempdir()) / "agyc-live-gate" / f"{args.tier}-{int(time.time())}"
    )
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "scorecard.json").write_text(json.dumps(scorecard, indent=2), encoding="utf-8")
    (out_dir / "summary.md").write_text(summary_md, encoding="utf-8")

    if args.json:
        print(json.dumps(scorecard, indent=2))
    else:
        print(summary_md)
        print(f"Artifacts written to: {out_dir}")

    verdict = scorecard["summary"]["verdict"]
    if verdict == "PASS":
        return 0
    if verdict == "QUOTA_BLOCKED":
        return 2
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
