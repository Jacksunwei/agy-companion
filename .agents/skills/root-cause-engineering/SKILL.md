---
name: root-cause-engineering
description: Run a structured 5-pass root-cause and anti-slop audit when debugging production or CI failures, authoring post-incident hardening PRs, reviewing or verifying non-trivial fixes, or auditing reused helpers promoted onto critical paths. Enforces log-first triage, contract alignment, N -> N+1 live-process lifecycle checks, test-double fidelity, and explicit decision graphs. Do NOT use for test-layer ownership or test-suite bloat alone (use cuj-testing) or Aux Panel UI/UX copy and layout rules (use product-ux.md).
---

# Root-Cause Engineering & Anti-Slop Audit

Run this workflow when investigating a real failure, scoping a fix or hardening PR, or verifying a non-trivial change. Skip passes that clearly do not apply, but never skip Pass 1 or Pass 2 on a bugfix or post-incident PR.

---

## Pass 1 — Slop-Cut Pass (Scope & Hardening Filter)

Evaluate every proposed change item before writing or approving code. Cut any item that fails this gate:

| Pattern | Verdict | Replacement |
| --- | --- | --- |
| Source-regex linter + allow-list in CI (`scripts/check.py`) | **Reject** | One behavioral test at the owning layer proving the runtime invariant. |
| Rewritten error message / "try again in 2 minutes" hint masking a mismatch | **Reject** | Fix the underlying contract or cache/protocol bug at the source. |
| Duplicating an invariant already tested in another layer | **Reject** | Keep the single owning test (see `cuj-testing`). |
| Unrequested confirmation modal, snooze/dismiss state, extra API route, or manual fallback step | **Reject** | Use the simplest direct action; rely on verified automatic behavior. |
| Redundant doc paragraphs restating code or incident history | **Reject** | Update only the canonical contract/invariant in 1–2 lines if behavior changed. |

---

## Pass 2 — Log & Contract Root-Cause Pass

1. **Read the raw failure artifact first.** Open the actual debug log, stderr output, HTTP trace, or crash report before forming a hypothesis.
   - **Reject:** Attributing the failure to external propagation lag, transient network flakes, or upstream bugs without log evidence ruling out local state.
2. **Trace the causal chain to a single root.** Walk caller → boundary → dependency until you find the exact state or invariant violation.
3. **Check source-of-truth alignment.** Compare the **read/check source** (version check, capability probe, config lookup) against the **write/execute sink** (installer, runner, API call).
   - **Pass:** Both read and execute resolve against the same channel/registry/contract, or an explicit verified bridge handles the difference.
   - **Reject:** Check reads Source A while action executes against Source B and papers over divergence with error-text handling.
4. **Check local cache & protocol state.** Verify whether stale client caches, conditional request headers, or implicit defaults cause deterministic local failures.

---

## Pass 3 — Critical-Path Boundary & `N → N+1` Lifecycle Pass

Never limit a review or design check to lines inside the git diff.

1. **Enumerate every helper on the active user flow**, including untouched functions promoted from secondary or manual paths onto a primary path.
2. **Audit each OS / runtime boundary** for every helper on that path:
   - Process spawn: `current_dir` (`cwd`), `PATH`, inherited environment variables, stdin/stdout/stderr handles, signal/detachment semantics.
   - Filesystem: atomic rename/swap vs. in-place overwrite, unlinked parent directories, symlinks, file locks, permissions.
   - Network / IPC: timeouts, redirects, local cache flags, auth headers.
3. **Trace `N → N+1` on a live process:**
   - Start with a long-running process (e.g., sidecar/proxy) already running from state `N`.
   - Execute the mutation (upgrade, reinstall, config reload, directory swap) producing state `N+1`.
   - Trigger the next action from the *same* still-running process before restart.
   - **Pass:** Every step succeeds cleanly or fails deterministically with an explicit contract.
   - **Reject:** Only cold-start run `1` was reasoned through, leaving run `N+1` broken on deleted `cwd`, stale handles, or cached metadata.

---

## Pass 4 — Test-Double Fidelity Pass

Inspect every stub, fake, mock, or fixture binary introduced or relied upon by the fix.

1. **List the real dependency's failure preconditions** (e.g., runtime calls `getcwd()` on startup, strict JSON/header validation, non-200 HTTP responses, local cache precedence).
2. **Compare against the test double:**
   - **Pass:** The test double enforces the same precondition that failed in production (or the test runs the real runtime/primitive in an isolated temp environment).
   - **Reject:** A permissive no-op script (e.g., `#!/bin/sh` echo stub) that silently passes even when `cwd` is deleted, required env vars are missing, or payload shape is invalid.
3. **Verify red-to-green causality:** Confirm the new regression test fails against the unpatched code for the *exact* production failure mode before applying the fix.

---

## Pass 5 — Decision-Graph & Speculative-Bloat Check

Apply before implementing multi-branch logic or presenting UI/workflow proposals:

1. **Surface the full decision matrix.** For any logic branching across channels, platforms, auth modes, or fallbacks, write an explicit table or decision graph covering every combination (`input state → branch → user-visible behavior`) and confirm edge cells before coding.
2. **Check automatic behavior before adding manual recovery.** Verify in code what the runtime already reloads, retries, or reconciles automatically; delete any proposed manual fallback step or UI chrome that duplicates it.
3. **Audit review artifacts for fidelity.** In UI mocks or screenshots, render unchanged surrounding controls accurately (no abbreviated placeholders) so reviewers can see the exact before/after delta.

---

## Audit Output Template

When reporting findings from this skill (in a PR review, verifier report, or incident post-mortem), keep the output compact and factual:

```markdown
- **Failure artifact inspected:** <exact log/trace/error line>
- **Root cause:** <contract/boundary mismatch in 1–2 sentences>
- **Reused boundaries audited (touched & untouched):** <helpers + OS/lifecycle checks>
- **N → N+1 live-process check:** <pass/fail + exact state transition>
- **Test-double fidelity:** <real precondition verified by regression test>
- **Slop cut / rejected:** <items removed or "none">
```
