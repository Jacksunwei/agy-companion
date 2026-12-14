"""Charter C1-scrubbed scorecard.json and summary.md generator."""

from __future__ import annotations

import platform
from datetime import datetime, timezone
from typing import Any

ALLOWED_STATUSES = frozenset(
    {"PASS", "FAIL", "QUOTA_BLOCKED", "BILLING_402", "SKIPPED_UNCONFIGURED"}
)


def compute_verdict(
    cases: list[dict[str, Any]],
    *,
    c1_c4_findings: list[str],
    preflight_errors: list[str],
) -> str:
    """Compute overall gate verdict from case statuses and invariant findings."""
    if c1_c4_findings or preflight_errors:
        return "FAIL"
    if any(c.get("status") in {"FAIL", "BILLING_402"} for c in cases):
        return "FAIL"
    if any(c.get("status") == "QUOTA_BLOCKED" for c in cases):
        return "QUOTA_BLOCKED"
    if not any(c.get("status") == "PASS" for c in cases):
        return "FAIL"
    return "PASS"


def _sanitize_case(raw: dict[str, Any]) -> dict[str, Any]:
    """Copy only strict C1-allowlisted metadata fields for a single case."""
    status = str(raw.get("status", "FAIL"))
    if status not in ALLOWED_STATUSES:
        status = "FAIL"
    usage = raw.get("usage_recorded") or {}
    checks = raw.get("checks") or {}
    return {
        "case_id": str(raw.get("case_id", "")),
        "provider": str(raw.get("provider", "")),
        "adapter": str(raw.get("adapter", "")),
        "model": str(raw.get("model", "")),
        "effort": raw.get("effort"),
        "status": status,
        "http_status": int(raw.get("http_status", 0) or 0),
        "retried": bool(raw.get("retried", False)),
        "latency_ms": int(raw.get("latency_ms", 0) or 0),
        "usage_recorded": {
            "input_tokens": int(usage.get("input_tokens", 0) or 0),
            "output_tokens": int(usage.get("output_tokens", 0) or 0),
            "cached_tokens": int(usage.get("cached_tokens", 0) or 0),
            "reasoning_tokens": int(usage.get("reasoning_tokens", 0) or 0),
        },
        "checks": {k: bool(v) for k, v in checks.items()},
        "error_category": raw.get("error_category"),
    }


def build_scorecard(
    *,
    binary_version: str,
    git_sha: str,
    tier: str,
    duration_s: float,
    cases: list[dict[str, Any]],
    preflight_errors: list[str] | None = None,
    warnings: list[str] | None = None,
    c1_c4_findings: list[str] | None = None,
) -> dict[str, Any]:
    """Build a strict C1/S9/S2-compliant release-gate scorecard dictionary."""
    sanitized_cases = [_sanitize_case(c) for c in cases]
    pre_errs = list(preflight_errors or [])
    c_findings = list(c1_c4_findings or [])
    warn_list = list(warnings or [])

    passed = sum(1 for c in sanitized_cases if c["status"] == "PASS")
    failed = sum(1 for c in sanitized_cases if c["status"] == "FAIL")
    quota_429 = sum(1 for c in sanitized_cases if c["status"] == "QUOTA_BLOCKED")
    billing_402 = sum(1 for c in sanitized_cases if c["status"] == "BILLING_402")
    skipped = sum(1 for c in sanitized_cases if c["status"] == "SKIPPED_UNCONFIGURED")

    verdict = compute_verdict(
        sanitized_cases,
        c1_c4_findings=c_findings,
        preflight_errors=pre_errs,
    )

    return {
        "run_metadata": {
            "binary_version": binary_version,
            "git_sha": git_sha,
            "tier": tier,
            "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "os": platform.system().lower(),
            "arch": platform.machine().lower(),
            "auth_source": "local_sandbox_copy",
        },
        "summary": {
            "total": len(sanitized_cases),
            "passed": passed,
            "failed": failed,
            "quota_429": quota_429,
            "billing_402": billing_402,
            "skipped_unconfigured": skipped,
            "duration_s": round(duration_s, 2),
            "verdict": verdict,
        },
        "preflight_errors": pre_errs,
        "warnings": warn_list,
        "c1_c4_findings": c_findings,
        "cases": sanitized_cases,
    }


def render_summary_markdown(scorecard: dict[str, Any]) -> str:
    """Render a concise Markdown summary safe for pasting into a Release PR."""
    meta = scorecard["run_metadata"]
    summ = scorecard["summary"]
    lines = [
        f"## Live E2E Release Gate (`{meta['tier']}` — `{summ['verdict']}`)",
        "",
        (
            f"- **Binary:** `{meta['binary_version']}` (`{meta['git_sha']}`) "
            f"on `{meta['os']}/{meta['arch']}`"
        ),
        (
            f"- **Counts:** {summ['passed']} passed, {summ['failed']} failed, "
            f"{summ['quota_429']} quota_429, {summ['billing_402']} billing_402, "
            f"{summ['skipped_unconfigured']} skipped ({summ['duration_s']}s)"
        ),
    ]
    if scorecard.get("preflight_errors"):
        lines.append("- **Preflight Errors:** " + "; ".join(scorecard["preflight_errors"]))
    if scorecard.get("warnings"):
        lines.append("- **Warnings:** " + "; ".join(scorecard["warnings"]))
    if scorecard.get("c1_c4_findings"):
        lines.append("- **C1/C4 Findings:** " + "; ".join(scorecard["c1_c4_findings"]))

    lines.extend(
        [
            "",
            "| Case | Provider | Adapter | Model | Status | HTTP | Latency | Tokens (in/out) |",
            "| :--- | :--- | :--- | :--- | :--- | :---: | :---: | :---: |",
        ]
    )
    for c in scorecard["cases"]:
        u = c["usage_recorded"]
        tok = f"{u['input_tokens']}/{u['output_tokens']}"
        lines.append(
            f"| `{c['case_id']}` | {c['provider']} | `{c['adapter']}` | `{c['model']}` | "
            f"**{c['status']}** | {c['http_status']} | {c['latency_ms']}ms | {tok} |"
        )
    lines.append("")
    return "\n".join(lines)
