---
name: repo-hygiene
description: Run ONLY when explicitly asked to "trim the tree", execute a periodic repo audit, or plan monolith splits. Never auto-trigger on feature/bugfix PRs, debugging (root-cause-engineering), or releases (release).
---

# Repository Hygiene & Trim Audit (`repo-hygiene`)

Run this runbook **only** when explicitly requested for periodic maintenance, a pre-minor audit, or monolith triage. Follow the **Report-First Gate** — never split code or delete docs without presenting the ranked triage report and receiving explicit confirmation.

## 1. Deterministic Pre-Flight (Run First)

Resolve Python 3.12+ and run both deterministic repo checks before inspecting files manually:

```bash
py="$(uv python find 3.12 || uv python find)"
export PATH="$(dirname "$py"):$PATH"
python3 -B scripts/check.py --audit
./scripts/agent_check.sh
```

`check.py --audit` outputs exact telemetry for:
- `[1]` `always_on` context budget (`AGENTS.md` + `always_on` rules vs `16,384 B` cap / `14,000 B` target)
- `[2]` `.agents/skills/` `description` bytes (`<= 450 B` cap, `<= 300 B` target, `< 2,200 B` total) and file sizes (`<= 16,384 B`)
- `[3]` `docs/` lifecycle findings (`docs/archive/` ban, `*-todo.md` ban, YAML frontmatter, `deferred` age, `docs/README.md` sync)
- `[4]` `crates/*/README.md` table cells exceeding `120` chars
- `[5]` Production LOC vs `#[cfg(test)]` test LOC leaderboard across Rust, TS, and Python

## 2. Four-Sweep Audit

1. **Docs & Proposals Lifecycle:** Flag any `docs/proposals/*.md` already implemented (ready to graduate into `docs/design/` + `git rm`), any `deferred` proposal aged `> 90` days without a tracking GitHub Issue, any stale `last_verified` date on canonical `docs/design/` or `docs/decisions/` files, and any `docs/README.md` drift.
2. **`.agents/` Context & Skill Budgets:** Confirm `always_on` prose stays `<= 14,000 B` (`16,384 B` hard cap) and skill `description`s stay `<= 300 B` (`< 1,600 B` total). Identify duplicated rules across `AGENTS.md`, `.agents/rules/`, and `.agents/skills/`.
3. **`crates/*/README.md` Conciseness:** Flag multi-sentence module-table cells (`> 120` chars) or stale descriptions that drift from crate public APIs. Keep crate READMEs to concise 1-clause module tables and public boundary summaries.
4. **Monolith Triage (`[5]` LOC Leaderboard):** Classify every oversized file using the **4-Archetype Monolith Matrix** before proposing any split — never judge by raw file line count alone:

| Archetype | Signal | Action |
| --- | --- | --- |
| **1. Mixed-Responsibility Prod Monolith** | `prod LOC > 1,500` spanning unrelated concerns (e.g., storage + HTTP + CLI + background polling) | **Split by domain boundary** into focused submodules with clean `mod.rs` / `pub(crate)` seams (`Track B`). |
| **2. Inline-Test-Inflated Small Prod Module** | Small `prod LOC` (`< 1,200`) bloated by `#[cfg(test)]` inline tests (`test LOC > 1,500`) | **Extract `tests.rs`** (sibling module via `#[cfg(test)] mod tests;`) — zero prod behavior change (`Track B`). |
| **3. Oversized Pure Test Suite** | Dedicated test file (`*/tests.rs`, `ui/tests/*.test.ts`) `> 2,500` LOC | **Prune duplication & split by CUJ/feature** only when tests violate the One-Home Rule or slow inner loops (`Track B`). |
| **4. Cohesive Single-Concern Module** | High `prod LOC` representing one dense protocol translator or parser table with clean helpers | **Leave intact** — splitting cohesive tables across files adds indirection without net clarity. |

## 3. Report-First Gate (Stop Before Editing)

Emit a ranked **Trim Triage Table** first and **stop for user confirmation** before writing code or splitting modules:

| Rank | Target | Archetype / Sweep | Prod / Test LOC or Bytes | Proposed Action & Track (`A` vs `B`) | Expected Net Clarity |
| --- | --- | --- | --- | --- | --- |
| 1 | `...` | `...` | `...` | `...` | `...` |

## 4. Track A vs. Track B Isolation & Net-Clarity Filter

- **Track A (zero version bump):** Touch only `docs/**`, `.agents/**`, `.github/**`, and root `*.md`. Never mix with `crates/*/README.md` or `plugin/**`.
- **Track B (version bump via `scripts/bump_version.py`):** Touch code, `crates/*/README.md`, `ui/`, `scripts/`, `plugin/`, or `e2e/` in small, single-concern PRs.
- **Net-Clarity / Anti-Slop Filter:** Never split a module if the result increases boilerplate or scatters tightly coupled invariants; never add new CI regex allow-lists or duplicate checks across layers; verify every doc removal against open GitHub Issues so no roadmap context is lost.
