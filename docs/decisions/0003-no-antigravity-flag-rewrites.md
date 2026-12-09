---
status: accepted
last_verified: 2026-12-09
---

# ADR 0003: No Rewriting of Antigravity Experiment Flags

- **Status:** Accepted
- **Scope:** Whether the proxy may modify `v1internal:listExperiments` responses, in particular the `orchestrator-model-roles` flag. That flag lists the models offered in Antigravity's **Orchestrator Model** / **Executor Model** settings.

---

## 1. Context

Antigravity reads its Orchestrator / Executor model candidates from the experiment flag `orchestrator-model-roles`. The flag is delivered by `POST /v1internal:listExperiments`, which already passes through the companion proxy. Appending companion picker IDs (`companion/…`) to that flag would make proxy models selectable as orchestrator or executor.

The Google Antigravity Terms of Service, §6 "Do not abuse, harm, interfere with, or disrupt the Service", forbid:
- **6(a):** using Antigravity OAuth tokens in third-party software outside the official Antigravity environment;
- **6(b):** "modifying or bypassing the Antigravity runtime".

The sanction is loss of Antigravity access. Supported extension points are ACP, CLI, MCP, plugins, hooks and skills.

## 2. Decision

The proxy **does not modify `listExperiments` or any other experiment, feature or policy flag**. It forwards those responses byte-for-byte.

Reasons:
- Rewriting flags changes Antigravity's runtime logic, not just a model menu. This is the most direct reading of 6(b).
- Executor turns would send `companion/…` model IDs inside orchestration requests to Google's servers, which makes the modification observable server-side.
- The benefit (proxy models as orchestrator or executor) does not justify putting users' Antigravity access at risk.

## 3. Consequences

- Companion models stay available in the model picker (`fetchAvailableModels` merging), but not in Orchestrator / Executor settings.
- A future proposal to change Antigravity behaviour must use a supported interface (plugin, hook, skill, MCP, ACP) rather than response rewriting.
- The remaining proxy behaviour still carries the residual 6(a) / 6(b) exposure that the project has always had:
  - CloudCode pass-through of the user's own token, sent by Antigravity itself;
  - additive model-picker merging.
