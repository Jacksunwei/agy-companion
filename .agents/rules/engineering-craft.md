---
trigger: always_on
---

# Engineering Craft & Anti-Slop Invariants

Always-on code, debugging, and architecture guardrails. Boundaries: UI copy/layout lives in [`product-ux.md`](product-ux.md); test-layer ownership in [`cuj-testing`](../skills/cuj-testing/SKILL.md); 5-pass failure triage in [`root-cause-engineering`](../skills/root-cause-engineering/SKILL.md).

## 1. Root Cause Over Symptom Patching

- **Align mismatched contracts at the source:** Unify diverging read/check sources and write/execute sinks directly — never mask mismatches with rewritten error strings, retry-hint banners, or error-text parsing.
- **Reject post-incident hardening slop:** Never add brittle source-regex CI allow-lists when one behavioral test proves the invariant, duplicate tests across layers, or pad docs with incident narration.
- **Keep fixes causal:** Every added line in a bugfix/hardening PR must trace to the verified root cause or its single owning regression test.

## 2. Log-First Failure Triage

- **Inspect the failure artifact first:** Read concrete logs, stderr, exit codes, or wire traces before blaming propagation delay, registry lag, or flaky CI.
- **Rule out local state first:** Check local caches, version pins, process env, and protocol headers before blaming upstream services.

## 3. Full-Contract Audit Beyond the Diff (`N → N+1`)

- **Audit reused primitives on promoted paths:** When elevating an untouched helper onto a primary flow, audit its full OS/runtime boundary (`cwd`, `PATH`, inherited env, open handles, locks, atomic swaps).
- **Trace `N → N+1` live-process lifecycles:** Verify how run `N` mutations (dir swaps, file rotation, cache updates) affect run `N+1` inside the same still-running process, not just cold-start runs.
- **Verify active paths, not diffs:** Cover the full execution path across module and process boundaries.

## 4. Test-Double Failure-Mode Fidelity

- **Preserve real failure preconditions:** Fakes/stubs at integration/E2E boundaries must fail under the same OS, filesystem, or protocol preconditions as the real dependency (e.g., invalid `cwd`, strict parsing, HTTP errors).
- **Ban permissive no-op doubles:** Never use trivial stub scripts that silently succeed when the real binary aborts.

## 5. No Speculative UX or State-Machine Bloat

- **Default to the simplest direct action:** Never invent confirmation modals, snooze/dismiss persistence fields, extra API routes, or manual recovery buttons for hypothetical edge cases.
- **Verify automatic behavior first:** Confirm what the runtime already handles automatically before adding fallback UI or state transitions.

## 6. Faithful Review Artifacts & Explicit Branching

- **Never abbreviate unchanged context:** Render real, unabbreviated surrounding controls in UI mocks/prototypes so diffs stay clear.
- **Surface multi-branch logic upfront:** Write the full decision matrix or truth table for channel/platform/fallback branches before coding.

## 7. Module & Test File Boundaries

- **Prevent monolith creep:** Before adding a new responsibility to a file already over `~1,200` prod LOC—or growing an inline `#[cfg(test)]` block past `~200` LOC—extract a focused submodule or sibling `tests.rs` (`#[cfg(test)] mod tests;`) instead of appending.
