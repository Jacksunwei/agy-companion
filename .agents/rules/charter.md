---
trigger: always_on
---

# Charter Guardrail

[`docs/CHARTER.md`](../../docs/CHARTER.md) holds the repo's non-negotiable hard rules (including **C1: never store, log, or retain user prompts, responses, tool payloads, or conversation text**).

- **Read first:** Read `docs/CHARTER.md` before designing or changing persistence, telemetry, logging, network I/O, auth, or host config.
- **Push back before coding:** If any request or proposal conflicts with `docs/CHARTER.md`, stop and push back explicitly — cite the rule, explain the risk, and suggest a compliant alternative. Never implement a Charter violation without explicit human approval to amend `docs/CHARTER.md`.
