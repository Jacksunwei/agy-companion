---
name: root-cause-engineering
description: 5-pass root-cause and anti-slop audit for CI/prod failures, hardening PRs, non-trivial fixes, or promoted helpers (log-first triage, contract alignment, N -> N+1 checks, test-double fidelity, decision graphs). Not for test bloat (cuj-testing).
---

# Root-Cause Engineering & Anti-Slop Audit

Run this workflow when investigating a real failure, scoping a fix or hardening PR, or verifying a non-trivial change. Never skip Pass 1 or Pass 2 on a bugfix or post-incident PR.

## Pass 1 — Slop-Cut Pass (Scope & Hardening Filter)

Cut any proposed change item that fails this gate:

| Pattern | Verdict | Replacement |
| --- | --- | --- |
| Source-regex linter + allow-list in CI (`scripts/check.py`) | **Reject** | One behavioral test at the owning layer proving the runtime invariant. |
| Rewritten error message / "try again" hint masking a mismatch | **Reject** | Fix the underlying contract or cache/protocol bug at the source. |
| Cross-layer duplicate test coverage | **Reject** | Keep the single owning test (see [`cuj-testing`](../cuj-testing/SKILL.md)). |
| Unrequested modal, snooze/dismiss state, extra API route, or manual fallback step | **Reject** | Use the simplest direct action; rely on verified automatic behavior. |
| Redundant doc paragraphs restating code or incident history | **Reject** | Update only the canonical contract/invariant in 1–2 lines if behavior changed. |

## Pass 2 — Log & Contract Root-Cause Pass

1. **Read the raw failure artifact first.** Inspect the actual debug log, stderr, HTTP trace, or crash report before forming a hypothesis; never blame propagation lag or flaky CI before ruling out local state.
2. **Trace the causal chain to a single root.** Walk caller → boundary → dependency to the exact invariant violation.
3. **Check source-of-truth alignment.** Compare the **read/check source** (version check, capability probe, config lookup) against the **write/execute sink** (installer, runner, API call) and unify divergence at the source.
4. **Check local cache & protocol state.** Verify stale caches, conditional headers, or implicit defaults.

## Pass 3 — Critical-Path Boundary & `N → N+1` Lifecycle Pass

Never limit review to lines inside the git diff:

1. **Enumerate every helper on the active flow**, including untouched helpers promoted from secondary paths.
2. **Audit each OS / runtime boundary:** process spawns (`current_dir`, `PATH`, inherited env, stdio, detachment), filesystem (atomic swap vs overwrite, unlinked parents, symlinks, locks, permissions), and network/IPC (timeouts, redirects, caches, auth headers).
3. **Trace `N → N+1` on a live process:** Start a long-running process at state `N`, execute the mutation (upgrade, reinstall, config reload, dir swap) to `N+1`, and trigger the next action from the *same* still-running process before restart. Reject fixes reasoned only for cold-start run `1`.

## Pass 4 — Test-Double Fidelity Pass

1. **List the real dependency's failure preconditions** (`getcwd()`, strict JSON/header checks, non-200 HTTP, cache precedence).
2. **Enforce them in the test double** (or run the real primitive/binary in an isolated temp root). Reject permissive no-op shell stubs that silently succeed when the real binary aborts.
3. **Verify red-to-green causality** against the unpatched code before applying the fix.

## Pass 5 — Decision-Graph & Speculative-Bloat Check

1. **Surface the full decision matrix** (`input state → branch → user-visible behavior`) for multi-branch channel, platform, or fallback logic before coding.
2. **Verify automatic runtime behavior first** before adding manual recovery buttons or fallback UI.
3. **Audit review artifacts for fidelity** — render unchanged surrounding controls accurately in UI mocks/screenshots.

## Audit Output Template

```markdown
- **Failure artifact inspected:** <exact log/trace/error line>
- **Root cause:** <contract/boundary mismatch in 1–2 sentences>
- **Reused boundaries audited (touched & untouched):** <helpers + OS/lifecycle checks>
- **N → N+1 live-process check:** <pass/fail + exact state transition>
- **Test-double fidelity:** <real precondition verified by regression test>
- **Slop cut / rejected:** <items removed or "none">
```
