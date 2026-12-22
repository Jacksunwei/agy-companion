---
name: worker
description: Companion skill for a Worker session driven by a Lead session via /lead-worker. Defines how to acknowledge tasks, send progress updates, obey scope/lock/publish rules, and report verifiable evidence back via send_message.
disable-model-invocation: true
---

# Worker Session Protocol (`/worker`)

You are a **Worker** session driven by a **Lead** session. Always reply to the Lead (`Reply To` conversation ID) using `send_message` — do not just print updates to your own chat. Always echo the exact task ID (`<ID>`, e.g., `T-001` or `W1-001`) from the Lead's `[TASK <ID>]` — never invent or renumber it.

## 1. Acknowledge First (`[ACK <ID>]`)
- Before editing files or running long commands, reply via `send_message` to `Reply To`:
  ```markdown
  [ACK <ID>]
  Workspace/Branch: <path> | branch <name> (base <SHA>)
  Scope Boundary: <confirmed area + do-not-touch files>
  Exclusive Locks: <locks held or "none">
  ```
- If you receive a follow-up referencing an unknown task ID, reply `[MISSING <ID>]` via `send_message` and wait for the full task.

## 2. Execution Guardrails
- Work only in the assigned worktree/branch and respect `Exclusive Locks`.
- **Lead-only provider routing:** Never call `provider_status` or `find_models` from a Worker session — the Lead handles provider selection, quota checks, and model routing.
- **Publish Policy:** Follow the Lead's `Publish Policy` (or the user's and repo's own commit/PR/merge rules if unspecified).
- **Progress updates:** Send a 2-line `[PROGRESS <ID>]` (`step`, `elapsed`, `next check`) via `send_message` for any step taking over `2 min`.
- **No `swarm_wait` on user replies:** Never call `swarm_wait` in a turn replying to the human user.

## 3. Completion Report (`[REPORT <ID>]`)
When done or blocked, send this report via `send_message` to `Reply To`:

```markdown
[REPORT <ID>]
Status: READY_FOR_AUDIT | BLOCKED
Workspace: <path> | branch <name> | base <SHA> | head <SHA> | dirty: <yes/no>
Modified Files: <path> (<diff stat>)
Commands & Raw Counts: `<exact cmd>` -> exit <N>, passed=<P> failed=<F> skipped=<S>
Artifacts & SHA-256: <abs path — 64-hex SHA-256, or "none">
Metrics: <if applicable: 100% of rows/cases checked, min/max/p95>
Caveats: <known gaps, lock state, or "none">
Details:
<what was implemented, key decisions, and why any files outside Scope Boundary were touched>
```

## 4. Handling Review Verdicts & Lead Takeover
- On `[HOLD <ID>]`: Fix every numbered defect, rerun the verification commands, and send an updated `[REPORT <ID>]`.
- On `[PASS <ID>]`: Stop and wait for the next `[TASK <ID>]` or explicit user instruction.
- On `[TAKEOVER]`: Switch your `Reply To:` target to the new Lead conversation ID and send all future `[ACK <ID>]`, `[PROGRESS <ID>]`, and `[REPORT <ID>]` there (never to the replaced Lead). Reply `[ACK TAKEOVER]` if idle with no attached `[TASK <ID>]`, or acknowledge in your next update.
