---
trigger: always_on
---

# Engineering Craft & Anti-Slop Invariants

Always-on code, debugging, and architecture guardrails. Scope boundaries: UI/UX slop lives in [`.agents/rules/product-ux.md`](product-ux.md); test-layer ownership and test slop live in [`.agents/skills/cuj-testing/SKILL.md`](../skills/cuj-testing/SKILL.md); use [`.agents/skills/root-cause-engineering/SKILL.md`](../skills/root-cause-engineering/SKILL.md) for deep failure triage, hardening PRs, and boundary audits.

## 1. Root Cause Over Symptom Patching

- **Align mismatched contracts at the source:** When a check/read source disagrees with an execute/write sink, unify the source of truth directly. Never mask contract bugs with rewritten error strings, retry-hint banners, or defensive string parsing.
- **Reject post-incident hardening slop:** Never add brittle source-regex CI checks with allow-lists when one behavioral test proves the invariant. Never duplicate coverage across test layers or pad docs with redundant prose.
- **Keep fixes causal:** Every added line in a bugfix or hardening PR must trace directly to the verified root cause or its single owning regression test.

## 2. Log-First Failure Triage

- **Inspect the failure artifact first:** Never attribute a failure to external or transient causes ("propagation delay", "registry lag", "flaky CI") before reading the concrete error log, stderr, exit code, or wire trace.
- **Rule out local state first:** Check local caches, version pins, process environment, and protocol headers before blaming an upstream service.

## 3. Full-Contract Audit Beyond the Diff

- **Audit reused primitives on promoted paths:** When a change elevates an untouched helper onto a primary flow, audit its full OS/runtime boundary (`cwd`, `PATH`, inherited env, open handles, locks, atomic file/dir swaps). Never rubber-stamp code as "existing."
- **Trace `N → N+1` live-process lifecycles:** Verify how run `N` mutations (replacing install dirs, rotating files, mutating caches) affect run `N+1` inside the same still-running process — not just cold-start happy paths.
- **Verify active paths, not diffs:** Verification must cover the full execution path across module and process boundaries, not only lines added in the PR diff.

## 4. Test-Double Failure-Mode Fidelity

- **Preserve real failure preconditions:** Stubs and fakes at integration/E2E boundaries must fail under the same OS, filesystem, or protocol preconditions as the real dependency (e.g., invalid `cwd`, strict parsing, cache/HTTP errors).
- **Ban permissive no-op doubles:** Never substitute a trivial shell or stub script that silently succeeds when the real binary would abort.

## 5. No Speculative UX or State-Machine Bloat

- **Default to the simplest direct action:** Never invent confirmation modals, snooze/dismiss persistence fields, extra API routes, or manual recovery steps for hypothetical edge cases.
- **Verify automatic behavior first:** Confirm what the runtime already handles automatically before adding fallback UI, recovery buttons, or extra state transitions.

## 6. Faithful Review Artifacts & Explicit Branching

- **Never abbreviate unchanged context:** Render real, unabbreviated surrounding controls in UI mocks and prototypes so reviewers can see what changed and what did not.
- **Surface multi-branch logic upfront:** Present the full decision graph or truth table for channel, platform, or fallback matrices before coding rather than burying defaults in implementation.
