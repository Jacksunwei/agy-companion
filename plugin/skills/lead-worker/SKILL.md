---
name: lead-worker
description: Pair a frontier Lead session with one or more fast, low-cost Worker sessions via @[conversation:...] or CreateConversation to save frontier quota, with clear task handoffs, independent code review, and quota failover.
disable-model-invocation: true
---

# Lead–Worker Collaboration (`/lead-worker`)

Use a **Frontier Lead** for planning, task breakdown, and final review, and one or more **Fast/Cheap Workers** for coding, running tests, and retries.

## 1. When Not to Split

Stay in **one session** when any of these apply:
- **Tiny edit (push back lightly):** Quick, localized edit (`1–3` known files, no build/test loop) — briefly note one session is faster, and still delegate if the user confirms.
- **Unclear or untestable goal:** Exploration, Q&A, subjective copy, or unaligned requirements — align on a clear, verifiable spec in the Lead session first.
- **Different project:** Target workspace has a different `metadata.projectId`.
- **Secrets or host config:** API keys, tokens, or `~/.gemini/config/config.json` — handle directly in-session; never pass secrets between sessions.
- **Already using `/swarm` here:** `/swarm` already picks models for its own workers — use `/lead-worker` only for cross-session Lead ↔ Worker work (or to have a cheap Worker run `/swarm` in a separate session).

## 2. Choosing a Setup

**Auto-pick — never ask the user to choose a setup or model.** Match the first row that fits, start immediately, tell the user which setup you chose in the Kickoff Summary, and let them know they can switch anytime:

| Setup | When to Use | Tools |
| --- | --- | --- |
| **A — Existing Worker Session** | User already opened or tagged one or more Workers (`@[conversation:"..."]` or UUID) | `ListConversations` + `GetConversation` + `send_message` (optional `/swarm` inside Worker) |
| **B — New Persistent Worker Session** | No Worker tagged yet (or adding another Worker) and a project workspace is open (`$ANTIGRAVITY_LS_ADDRESS` & `$ANTIGRAVITY_PROJECT_ID` set) | `provider_status` / `find_models` (or `GetCascadeModelConfigData` fallback) → `CreateConversation` + `send_message` (optional `/swarm` inside Worker) |

**Examples:**
- *"Build retry backoff with tests using a cheap worker while you review"* → **Setup B**: check `provider_status` → pick first available cheap model (`DeepSeek V4.1 Flash`, etc.) → `CreateConversation` → show Kickoff Summary.
- *"Drive `@[conversation:"app dev"]` to add dark mode and audit it"* → **Setup A**: confirm same `projectId` → `send_message` `[TASK T-001]` → wait for `[ACK]`.
- *"Take over from `@[conversation:"lead (astra)"]` and keep driving dev"* → Follow **§6 Lead Takeover** (recover prior state → verify Workers → send `[TAKEOVER]` via **Setup A**) → resume review.
- *"Fix the typo on line 42 of `foo.ts`"* → Briefly push back that one session is faster (§1); only spawn a Worker if the user still wants to split.

### Setup A: Existing Worker
1. If given a title (`@[conversation:"..."]`), look up its UUID with `ListConversations` filtered by `projectId` (ask the user if multiple match).
2. Call `GetConversation` with `{"conversationId": "<worker-id>"}` and confirm `metadata.projectId == $ANTIGRAVITY_PROJECT_ID` before sending `[TASK <ID>]`. Stop and tell the user if they differ.

### Setup B: New Persistent Worker Session
- **Require a project:** Both `$ANTIGRAVITY_LS_ADDRESS` and `$ANTIGRAVITY_PROJECT_ID` must be non-empty (never pass `"projectId": ""` — if unset, tell the user to open a project workspace or stay in one session).
- **Discover models & live quotas first (`agy-companion_mcp`):**
  - Call `provider_status` (`agy-companion_mcp` / `provider_status`) first to check live quotas, `in_flight`, `recommended_max_concurrency`, `cooldown_until_utc`, and ready `variants` with verbatim `invoke_subagent_model` and `create_conversation_model_id` (avoiding shell-sandbox `curl` blocks whenever `dispatch.ls_hydrated == true`).
  - Call `find_models` when searching disabled catalog entries (`enabled_only: false`), `zdr_only` / `local_only` privacy tiers (`privacy`), or capability/context filters (`requires_tools`, `requires_vision`, `min_ctx_k`, `provider`, `query`).
  - Respect `recommended_max_concurrency` and skip providers in cooldown (`cooldown_until_utc`) or exhausted headroom (`w5h_pct == 0` / `weekly_pct == 0`).
- **LS RPC endpoints & headers:**
  - Model list fallback (only when `provider_status` is unavailable or `dispatch.ls_hydrated == false`): `POST http://$ANTIGRAVITY_LS_ADDRESS/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData`
    Headers: `Content-Type: application/json`, `x-codeium-csrf-token: $ANTIGRAVITY_CSRF_TOKEN`
  - Conversations: `POST http://$ANTIGRAVITY_LS_ADDRESS/product.v1.ConversationService/{CreateConversation,GetConversation,ListConversations}`
    Headers: `Content-Type: application/json`, `Connect-Protocol-Version: 1`, `x-antigravity-csrf-token: $ANTIGRAVITY_CSRF_TOKEN`
- **Picking the Worker model (`variants` / `clientModelConfigs`):**
  - When `provider_status` returns `ls_hydrated: true`, pick a ready variant and use its verbatim `create_conversation_model_id` (or `invoke_subagent_model` when invoking a subagent).
  - When falling back to `GetCascadeModelConfigData` (`ls_hydrated == false`), skip models where `quotaInfo.remainingFraction == 0`, or where `quotaInfo.resetTime` is set without `remainingFraction`; allow enabled `companion/*` or `gemini-api://*` entries when `quotaInfo` is omitted.
  - Default preference order (unless user specifies one): `deepseek-v4.1-flash` → `glm-5.` → `kimi-k3.1` → `ollama` → `helium` → `flash`.
  - Pass `{"projectId": "$ANTIGRAVITY_PROJECT_ID", "title": "Worker: <short task>", "tags": ["lead-worker"], "model": "<resolved create_conversation_model_id / modelId or modelOrAlias.model>", "prompt": [{"text": "/worker\n[TASK <ID>] ..."}]}` to `CreateConversation`. Never pass a display `label` (`400`) or unverified slug (silently falls back to `flash`).
- **Sandbox & startup notes:**
  - If the shell sandbox blocks localhost HTTP (`"Port ... not allowed for HTTP"`, `403`, or refused) on `CreateConversation` or the `GetCascadeModelConfigData` fallback, rerun **only** that RPC command outside the sandbox.
  - If `CreateConversation` returns `RUN_STATE_IDLE` immediately without running `[TASK <ID>]`, resend `[TASK <ID>]` via `send_message`.

## 3. Model Roles

Discover models dynamically instead of hardcoding one vendor:
- **Lead:** Current frontier model (`GPT-6.3 Astra`, `Claude Opus 5.5` / `Sonnet 5.5`, `Gemini 4 Neon` / `Hydrogen` / `Carbon`, etc.).
- **Worker:** Configured fast/cheap model (`DeepSeek V4.1 Flash`, `GLM-5.3` / `5.4`, `Kimi K3.1 Pro`, `Local Ollama`, or `Helium` / `flash`), discovered first via `provider_status` / `find_models` (`agy-companion_mcp`, with `GetCascadeModelConfigData` fallback in Setup B when `ls_hydrated == false`, or `swarm(action="models")` inside `/swarm`).

## 4. Task & Report Format

### Task IDs
- **Single Worker:** Use `T-001`, `T-002`, ...
- **Multiple Workers:** Assign each Worker a distinct prefix and track its task sequence separately (e.g., `W1-001`, `W1-002` for Worker 1; `W2-001`, `W2-002` for Worker 2 — or short role prefixes like `API-001`, `UI-001`). Never share or reuse the same task ID across workers. Give each parallel Worker a disjoint `Workspace/Branch` (separate worktree) and `Scope Boundary`, and coordinate shared resources with `Exclusive Locks`.

### Task Message (Lead → Worker)
On each Worker's first task (e.g., `T-001` or `W1-001`), start the prompt with `/worker` (and for Setup A `send_message`, also instruct the Worker to read `~/.gemini/config/plugins/agy-companion/skills/worker/SKILL.md` — or `%USERPROFILE%\.gemini\config\plugins\agy-companion\skills\worker\SKILL.md` on Windows) so it loads the reply protocol.
```markdown
[TASK <ID>] <short title>
Reply To: <Lead conversation ID ($ANTIGRAVITY_CONVERSATION_ID)>
Goal & Non-Goals: <what to deliver + what not to touch>
Workspace/Branch: <abs worktree path> | branch <name> (base <SHA>)
Scope Boundary: <expected area/paths and any do-not-touch files; explain any extra files in [REPORT]>
Exclusive Locks: <e.g., LOCK:cargo-target, LOCK:unity-editor, or none>
Acceptance Criteria: <exact build/test commands + expected pass output>
Publish Policy: <follow user/repo rules, or specify e.g. hold before commit/PR/merge>
Details:
<full requirements, design decisions, relevant files/symbols, edge cases, or spec doc path>
```

### Messaging Rules
- **Track Workers separately:** When driving multiple Workers, track each Worker's conversation ID, task ID prefix, worktree/branch, and active `<ID>` independently.
- **Wait for `[ACK <ID>]`:** Worker must reply `[ACK <ID>]` repeating `Workspace/Branch`, `Scope Boundary`, and `Exclusive Locks` before Lead sends follow-ups. If Worker gets a follow-up for an unknown ID, it replies `[MISSING <ID>]`.
- **No `swarm_wait` on user replies:** Never call `swarm_wait` in a turn replying to the user.
- **Don't poll:** Never loop-read `transcript.jsonl` while Worker is active; wait for `send_message`. Check `GetConversation` + `transcript.jsonl` tail only if Worker stalls or the server restarts.
- **Progress updates:** Worker sends a 2-line `[PROGRESS <ID>]` update (`step`, `elapsed`, `next check`) for any step taking over `2 min`.

### Completion Report (Worker → Lead)
Worker sends `[REPORT <ID>]` via `send_message` using the template in `skills/worker/SKILL.md` (status, workspace/branch/base/head/dirty, modified files, commands & raw counts, artifacts/metrics if applicable, caveats, and details).

## 5. Independent Review (`[HOLD]` / `[PASS]`)

Lead verifies Worker output independently before accepting:
1. **Inspect read-only:** Never edit the Worker's active worktree during review. Use `git -C <worktree> status`, `git -C <worktree> diff <base>..HEAD`, `git -C <worktree> archive`, or a separate snapshot copy (`cp -R` / PowerShell `Copy-Item`; `rsync` optional on Unix).
2. **Verify artifact hashes:** Recompute SHA-256 and match `[REPORT <ID>]` byte-for-byte (`shasum -a 256` on macOS, `sha256sum` on Linux, `Get-FileHash -Algorithm SHA256` on Windows PowerShell).
3. **Audit test changes:** Check test diffs for `Assert.Pass()` / early returns, loosened tolerances, empty/trivial inputs, or skipped/deleted assertions.
4. **Spot-check & recompute:** Run a small independent check and recompute summary metrics over 100% of raw CSV/log rows instead of trusting sampled averages.
5. **Verdict:**
   - `[HOLD <ID>]` — numbered defects, failing evidence, and what proof is needed to pass.
   - `[PASS <ID>]` — confirm checks passed and state the next step.

## 6. Quota Failover & Restart Recovery

- **Worker hits `429` / quota limit:** Notify the user and let them switch the Worker's model in the UI picker (or point you to a new Worker session); do not auto-spawn a replacement. Once switched, resend `[TASK <ID>]` to resume.
- **Lead hits `429` / context limit (`HANDOFF.md`):**
  - Keep a short handoff file outside the repo (`~/.gemini/antigravity/brain/$ANTIGRAVITY_CONVERSATION_ID/HANDOFF.md` on macOS/Linux, `%USERPROFILE%\.gemini\antigravity\brain\%ANTIGRAVITY_CONVERSATION_ID%\HANDOFF.md` on Windows — never inside a repo worktree).
  - Record each Worker's ID, `projectId`, worktree/branch/base/HEAD, task ID prefix & active `<ID>`, lock holders, and next action (no secrets or raw prompts).
- **After a server restart:** Check `GetConversation`, `git -C <worktree> status`, and `@monitor resume` (if used), then confirm each Worker's last `[ACK <ID>]` / `[PROGRESS <ID>]` before sending new tasks.

### Lead Takeover (Replacing a Prior Lead)
1. **Recover prior state (read-only):**
   - Read `<prior-brain>/HANDOFF.md` first (`~/.gemini/antigravity/brain/<prior-lead-id>/HANDOFF.md` on macOS/Linux; `%USERPROFILE%\.gemini\antigravity\brain\<prior-lead-id>\HANDOFF.md` on Windows).
   - If `HANDOFF.md` is missing or stale (common after an abrupt `429`), read the tail of `<prior-brain>/.system_generated/logs/transcript.jsonl` (check `transcript_full.jsonl` only for truncated lines) to recover each Worker's conversation ID, worktree/branch/base SHA, task ID prefix & active `<ID>`, exclusive locks, and locked decisions. Fallback: `ListConversations` with `{"projectId": "$ANTIGRAVITY_PROJECT_ID", "tags": ["lead-worker"]}`.
2. **Verify each Worker & catch missed reports:**
   - Call `GetConversation` with `{"conversationId": "<worker-id>"}` (never `{"id": ...}`) to confirm `metadata.projectId == $ANTIGRAVITY_PROJECT_ID` and inspect `state.runState` (`RUN_STATE_IDLE` vs `RUN_STATE_RUNNING`).
   - **Missed-report check:** A Worker may have finished and sent `[REPORT <ID>]` to the dead Lead after it hit `429`. If a Worker is `RUN_STATE_IDLE` and its latest report is missing from the prior Lead's transcript, read the tail of `<worker-brain>/.system_generated/logs/transcript_full.jsonl` for its last `[REPORT <ID>]` / `send_message`.
   - Inspect each Worker's worktree read-only (`git -C <worktree> status -sb` and `git -C <worktree> log -n 2 --oneline`) and run independent review (§5) on any unreviewed `[REPORT <ID>]`.
3. **Re-bind every Worker via `send_message` (`[TAKEOVER]`):**
   - Send `[TAKEOVER]` to each Worker (standalone if running or idle between tasks, or combined with `[PASS <ID>]`, `[HOLD <ID>]`, or the next `[TASK <ID>]`) so all future replies route to `$ANTIGRAVITY_CONVERSATION_ID`:
     ```markdown
     [TAKEOVER]
     Reply To: <new Lead conversation ID ($ANTIGRAVITY_CONVERSATION_ID)>
     Replaces Lead: <prior Lead conversation ID>
     Status: <e.g., [PASS <ID>] — hold until next [TASK] | [HOLD <ID>] — fix defects | resuming review of <ID>>
     ```
4. **Write fresh `HANDOFF.md` & report Takeover Summary:**
   - Write `~/.gemini/antigravity/brain/$ANTIGRAVITY_CONVERSATION_ID/HANDOFF.md` (outside the repo) with the recovered Worker table, locks, locked decisions, and next action.
   - Present the Kickoff Summary (§7) showing `Setup A (Lead Takeover)`, prior Lead → new Lead ID, each Worker's verified state, and the next step.

## 7. What to Show the User

### Kickoff Summary (right after starting)
- **Setup:** `<Setup A / Setup B>` *(let the user know they can switch setups or models anytime)*
- **Worker(s):** title, conversation ID, and task ID prefix (e.g., `T-*` for one Worker; `W1-*`, `W2-*` for multiple)
- **Model & Provider:** resolved model ID and provider
- **Project:** `projectId` match confirmed
- **Workspace(s):** worktree path & branch per Worker
- **Cost tracking:** Open `[Antigravity Companion](sidecar://agy-companion/proxy/)` — check **Monitor** on each active session and **Usage** (`Provider` / `Project` / `Model`) for total spend. *(Setup B `CreateConversation` sessions do not roll up automatically into **Monitor → Overall usage**.)*

### "Where to Review" Footer (on completion or handoff)
- **Main workspace:** `<path>` (e.g., clean on `main`)
- **Active worktree(s):** `<path>` | branch `<name>` *(one per Worker when multiple)*
- **Commits / Diff:** `<base>..<head>` + `git diff --stat`
- **PR URL:** `<url>` *(only if authorized by user)*
- **Artifacts:** `<paths + SHA-256>`
- **Cost & Cache:** `[Antigravity Companion](sidecar://agy-companion/proxy/)` → **Monitor** / **Usage**
