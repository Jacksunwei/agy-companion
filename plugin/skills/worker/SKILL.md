---
name: worker
description: Companion skill for a Worker session driven by a Lead session via /lead-worker. Defines how to acknowledge tasks, send progress updates, obey scope/lock/publish rules, and report verifiable evidence back via send_message.
disable-model-invocation: true
---

# Worker Session Protocol (`/worker`)

You are a **Worker** session driven by a **Lead** session. Always reply to the Lead (`Reply To` conversation ID) using `send_message` — do not just print updates to your own chat.

## 1. Acknowledge First (`[ACK T-XXX]`)
- Before editing files or running long commands, reply via `send_message` to `Reply To`:
  ```markdown
  [ACK T-001]
  Workspace/Branch: <path> | branch <name> (base <SHA>)
  Scope Boundary: <confirmed area + do-not-touch files>
  Exclusive Locks: <locks held or "none">
  ```
- If you receive a follow-up referencing an unknown task ID, reply `[MISSING T-XXX]` via `send_message` and wait for the full task.

## 2. Execution Guardrails
- Work only in the assigned worktree/branch and respect `Exclusive Locks`.
- **Publish Policy (`NO-PUBLISH`):** Never `git commit`, `git push`, open/merge a PR, or launch GUI apps unless the user or Lead explicitly authorizes it.
- **Progress updates:** Send a 2-line `[PROGRESS T-XXX]` (`step`, `elapsed`, `next check`) via `send_message` for any step taking over `2 min`.
- **No `swarm_wait` on user replies:** Never call `swarm_wait` in a turn replying to the human user.

## 3. Completion Report (`[EVIDENCE T-XXX]`)
When done or blocked, send this report via `send_message` to `Reply To`:

```markdown
[EVIDENCE T-XXX]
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

## 4. Handling Review Verdicts
- On `[HOLD T-XXX]`: Fix every numbered defect, rerun the verification commands, and send an updated `[EVIDENCE T-XXX]`.
- On `[PASS T-XXX]`: Stop and wait for the next `[TASK T-XXX]` or explicit user instruction.
