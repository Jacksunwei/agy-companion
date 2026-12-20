---
name: lead-worker
description: Pair a frontier Lead session with a fast, low-cost Worker session via @[conversation:...], CreateConversation, or invoke_subagent to save frontier quota, with clear task handoffs, independent code review, and quota failover.
disable-model-invocation: true
---

# Lead–Worker Collaboration (`/lead-worker`)

Use a **Frontier Lead** for planning, task breakdown, and final review, and a **Fast/Cheap Worker** for coding, running tests, and retries.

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
| **A — Existing Worker Session** | User already opened or tagged a Worker (`@[conversation:"..."]` or UUID) | `ListConversations` + `GetConversation` + `send_message` (optional `/swarm` inside Worker) |
| **B — New Persistent Worker Session** | No Worker tagged yet and a project workspace is open (`$ANTIGRAVITY_LS_ADDRESS` & `$ANTIGRAVITY_PROJECT_ID` set) | `GetCascadeModelConfigData` → `CreateConversation` + `send_message` (optional `/swarm` inside Worker) |

*(Fallback: if `$ANTIGRAVITY_PROJECT_ID` is unset in a folderless chat, never pass `"projectId": ""` to `CreateConversation` — call `invoke_subagent` with a cheap/fast `Model`, `Role`, and `Workspace` instead.)*

**Examples (start immediately, zero setup questions):**
- *"Build retry backoff with tests using a cheap worker while you review"* → **Setup B**: pick first available cheap model (`DeepSeek V4.1 Flash`, etc.) → `CreateConversation` → show Kickoff Summary.
- *"Drive `@[conversation:"app dev"]` to add dark mode and audit it"* → **Setup A**: confirm same `projectId` → `send_message` `[TASK T-001]` → wait for `[ACK]`.
- *"Take over from `@[conversation:"lead (astra)"]` and keep driving dev"* → Read prior `HANDOFF.md` → send Lead takeover to Worker (**Setup A**) → resume review.
- *"Fix the typo on line 42 of `foo.ts`"* → Briefly push back that one session is faster (§1); only spawn a Worker if the user still wants to split.

### Setup A: Existing Worker
1. If given a title (`@[conversation:"..."]`), look up its UUID with `ListConversations` filtered by `projectId` (ask the user if multiple match).
2. Call `GetConversation` and confirm `metadata.projectId == $ANTIGRAVITY_PROJECT_ID` before sending `[TASK T-001]`. Stop and tell the user if they differ.

### Setup B: New Persistent Worker Session
- **Require a project:** Both `$ANTIGRAVITY_LS_ADDRESS` and `$ANTIGRAVITY_PROJECT_ID` must be non-empty (otherwise use the `invoke_subagent` fallback above).
- **LS RPC endpoints & headers:**
  - Model list: `POST http://$ANTIGRAVITY_LS_ADDRESS/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData`
    Headers: `Content-Type: application/json`, `x-codeium-csrf-token: $ANTIGRAVITY_CSRF_TOKEN`
  - Conversations: `POST http://$ANTIGRAVITY_LS_ADDRESS/product.v1.ConversationService/{CreateConversation,GetConversation,ListConversations}`
    Headers: `Content-Type: application/json`, `Connect-Protocol-Version: 1`, `x-antigravity-csrf-token: $ANTIGRAVITY_CSRF_TOKEN`
- **Picking the Worker model (`clientModelConfigs`):**
  - Query `GetCascadeModelConfigData` first. Skip models where `quotaInfo.remainingFraction == 0`, or where `quotaInfo.resetTime` is set without `remainingFraction`.
  - Allow enabled `companion/*` or `gemini-api://*` entries when `quotaInfo` is omitted.
  - Pass the resolved `modelId` (e.g., `companion/deepseek-v4.1-flash-high`) or `modelOrAlias.model` (`MODEL_PLACEHOLDER_M...`) together with `"prompt": [{"text": "..."}]` in `CreateConversation`. Never pass a display `label` (`400`) or unverified slug (silently falls back to `flash`).
- **Sandbox & startup notes:**
  - If the shell sandbox blocks localhost HTTP (`"Port ... not allowed for HTTP"`, `403`, or refused), rerun **only** that RPC command outside the sandbox.
  - If `CreateConversation` returns `RUN_STATE_IDLE` immediately without running `[TASK T-001]`, resend `[TASK T-001]` via `send_message`.

**macOS / Linux (`curl` + `python3`)**:
```bash
test -n "${ANTIGRAVITY_PROJECT_ID:-}" || { echo "ANTIGRAVITY_PROJECT_ID unset" >&2; exit 1; }

MODEL=$(curl -sS -X POST "http://${ANTIGRAVITY_LS_ADDRESS}/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData" \
  -H "Content-Type: application/json" \
  -H "x-codeium-csrf-token: ${ANTIGRAVITY_CSRF_TOKEN}" \
  -d '{}' | python3 -c '
import json, sys
cfgs = json.load(sys.stdin).get("clientModelConfigs", [])
prefs = ("deepseek-v4.1-flash", "glm-5.", "kimi-k3.1", "ollama", "helium", "flash")
for p in prefs:
    for c in cfgs:
        mid = c.get("modelId") or (c.get("modelOrAlias") or {}).get("model") or ""
        q = c.get("quotaInfo") or {}
        exhausted = (q.get("remainingFraction") == 0) or ("resetTime" in q and q.get("remainingFraction") is None)
        if p in mid.lower() and not exhausted:
            print(mid); sys.exit(0)
')
test -n "$MODEL" || { echo "No eligible worker model found" >&2; exit 1; }

curl -sS -X POST "http://${ANTIGRAVITY_LS_ADDRESS}/product.v1.ConversationService/CreateConversation" \
  -H "Content-Type: application/json" \
  -H "Connect-Protocol-Version: 1" \
  -H "x-antigravity-csrf-token: ${ANTIGRAVITY_CSRF_TOKEN}" \
  -d "$(python3 -c 'import json, os, sys; print(json.dumps({
    "projectId": os.environ["ANTIGRAVITY_PROJECT_ID"],
    "title": "Worker: <short task>",
    "tags": ["lead-worker"],
    "model": sys.argv[1],
    "prompt": [{"text": "[TASK T-001] ..."}]
  }))' "$MODEL")"
```

**Windows PowerShell (`Invoke-RestMethod`)**:
```powershell
if (-not $env:ANTIGRAVITY_PROJECT_ID) { throw "ANTIGRAVITY_PROJECT_ID unset" }

$cfg = Invoke-RestMethod -Method Post `
  -Uri "http://$env:ANTIGRAVITY_LS_ADDRESS/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData" `
  -ContentType "application/json" `
  -Headers @{ "x-codeium-csrf-token" = $env:ANTIGRAVITY_CSRF_TOKEN } `
  -Body "{}"
$prefs = @("deepseek-v4\.1-flash", "glm-5\.", "kimi-k3\.1", "ollama", "helium", "flash")
$modelId = $null
:outer foreach ($p in $prefs) {
  foreach ($c in $cfg.clientModelConfigs) {
    $id = if ($c.modelId) { $c.modelId } elseif ($c.modelOrAlias) { $c.modelOrAlias.model } else { "" }
    $q = $c.quotaInfo
    $exhausted = ($q -and ($q.remainingFraction -eq 0 -or ($q.resetTime -and $null -eq $q.remainingFraction)))
    if ($id -and (-not $exhausted) -and ($id -match $p)) { $modelId = $id; break outer }
  }
}
if (-not $modelId) { throw "No eligible worker model found" }

$body = @{
  projectId = "$env:ANTIGRAVITY_PROJECT_ID"
  title     = "Worker: <short task>"
  tags      = @("lead-worker")
  model     = "$modelId"
  prompt    = @(@{ text = "[TASK T-001] ..." })
} | ConvertTo-Json -Depth 4
Invoke-RestMethod -Method Post `
  -Uri "http://$env:ANTIGRAVITY_LS_ADDRESS/product.v1.ConversationService/CreateConversation" `
  -ContentType "application/json" `
  -Headers @{ "Connect-Protocol-Version" = "1"; "x-antigravity-csrf-token" = $env:ANTIGRAVITY_CSRF_TOKEN } `
  -Body $body
```

## 3. Model Roles

Discover models dynamically instead of hardcoding one vendor:
- **Lead:** Current frontier model (`GPT-6.3 Astra`, `Claude Opus 5.5` / `Sonnet 5.5`, `Gemini 4 Neon` / `Hydrogen` / `Carbon`, etc.).
- **Worker:** Configured fast/cheap model (`DeepSeek V4.1 Flash`, `GLM-5.3` / `5.4`, `Kimi K3.1 Pro`, `Local Ollama`, or `Helium` / `flash`), found via `GetCascadeModelConfigData` (Setup B), `swarm(action="models")` (inside `/swarm`), or `invoke_subagent` `Model` list (folderless fallback).

## 4. Task & Report Format

### Task Message (Lead → Worker)
```markdown
[TASK T-001] <short title>
Scope: <deliverable + out-of-scope items>
Workspace/Branch: <abs worktree path> | branch <name> (base <SHA>)
Owned Files: <paths/globs this worker owns — edit nothing else>
Exclusive Locks: <e.g., LOCK:cargo-target, LOCK:unity-editor, or none>
Acceptance Criteria: <exact build/test commands + expected pass output>
Publish Policy: NO-PUBLISH (never commit, push, open PR, or launch GUI apps without approval)
```

### Messaging Rules
- **Wait for `[ACK T-XXX]`:** Worker must reply `[ACK T-XXX]` repeating `Workspace/Branch`, `Owned Files`, and `Exclusive Locks` before Lead sends follow-ups. If Worker gets a follow-up for an unknown ID, it replies `[MISSING T-XXX]`.
- **No `swarm_wait` on user replies:** Never call `swarm_wait` in a turn replying to the user.
- **Don't poll:** Never loop-read `transcript.jsonl` while Worker is active; wait for `send_message`. Check `GetConversation` + `transcript.jsonl` tail only if Worker stalls or the server restarts.
- **Progress updates:** Worker sends a 2-line `[PROGRESS T-XXX]` update (`step`, `elapsed`, `next check`) for any step taking over `2 min`.

### Completion Report (Worker → Lead)
```markdown
[EVIDENCE T-XXX]
Status: READY_FOR_AUDIT | BLOCKED
Workspace: <path> | branch <name> | base <SHA> | head <SHA> | dirty: <yes/no>
Modified Files: <path> (<diff stat>)
Artifacts & SHA-256: <abs path> — <64-hex SHA-256>
Commands & Raw Counts: `<exact cmd>` -> exit <N>, passed=<P> failed=<F> skipped=<S>
Full-Dataset Metrics: <100% of rows/cases checked, min/max/p95>
Caveats: <known gaps, lock state, or "none">
```

## 5. Independent Review (`[HOLD]` / `[PASS]`)

Lead verifies Worker output independently before accepting:
1. **Inspect read-only:** Never edit the Worker's active worktree during review. Use `git -C <worktree> status`, `git -C <worktree> diff <base>..HEAD`, `git -C <worktree> archive`, or a separate snapshot copy (`cp -R` / PowerShell `Copy-Item`; `rsync` optional on Unix).
2. **Verify artifact hashes:** Recompute SHA-256 and match `[EVIDENCE T-XXX]` byte-for-byte (`shasum -a 256` on macOS, `sha256sum` on Linux, `Get-FileHash -Algorithm SHA256` on Windows PowerShell).
3. **Audit test changes:** Check test diffs for `Assert.Pass()` / early returns, loosened tolerances, empty/trivial inputs, or skipped/deleted assertions.
4. **Spot-check & recompute:** Run a small independent check and recompute summary metrics over 100% of raw CSV/log rows instead of trusting sampled averages.
5. **Verdict:**
   - `[HOLD T-XXX]` — numbered defects, failing evidence, and what proof is needed to pass.
   - `[PASS T-XXX]` — confirm checks passed and state the next step.

## 6. Quota Failover & Restart Recovery

- **Worker hits `429` / quota limit (fastest first):**
  1. Inside `/swarm`: run `swarm(action="models")` → `swarm(action="model", ...)` to switch models in place.
  2. Switch the Worker's model in the UI picker and resend `[TASK T-XXX]`.
  3. Spawn a replacement Worker via `CreateConversation` on the **same** worktree/branch with `[TASK T-XXX]` + current `HEAD` SHA.
- **Lead hits `429` / context limit (`HANDOFF.md`):**
  - Keep a short handoff file outside the repo at:
    - macOS/Linux: `~/.gemini/antigravity/brain/$ANTIGRAVITY_CONVERSATION_ID/HANDOFF.md`
    - Windows: `%USERPROFILE%\.gemini\antigravity\brain\%ANTIGRAVITY_CONVERSATION_ID%\HANDOFF.md`
  - Never write a `brain/` folder inside a repo worktree.
  - **No secrets:** Include zero API keys, OAuth tokens, `$ANTIGRAVITY_CSRF_TOKEN`, or raw prompt logs. Record only Worker ID, `projectId`, worktree/branch/base/HEAD, active `T-XXX`, lock holders, and next action.
- **After a server restart:** Check `GetConversation`, `git -C <worktree> status`, and `@monitor resume` (if used), then confirm the Worker's last `[ACK T-XXX]` / `[PROGRESS T-XXX]` before sending new tasks.

## 7. What to Show the User

### Kickoff Summary (right after starting)
- **Setup:** `<Setup A / Setup B>` *(let the user know they can switch setups or models anytime)*
- **Worker:** title & conversation ID (or subagent role/ID)
- **Model & Provider:** resolved model ID and provider
- **Project:** `projectId` match confirmed (Setup A/B) or subagent workspace mode (folderless fallback)
- **Workspace:** worktree path & branch (`NO-PUBLISH`)
- **Cost tracking:** Open `[Antigravity Companion](sidecar://agy-companion/proxy/)` — check **Monitor** on each active session and **Usage** (`Provider` / `Project` / `Model`) for total spend. *(Setup B `CreateConversation` sessions do not roll up automatically into **Monitor → Overall usage**.)*

### "Where to Review" Footer (on completion or handoff)
- **Main workspace:** `<path>` (e.g., clean on `main`)
- **Active worktree:** `<path>` | branch `<name>`
- **Commits / Diff:** `<base>..<head>` + `git diff --stat`
- **PR URL:** `<url>` *(only if authorized by user)*
- **Artifacts:** `<paths + SHA-256>`
- **Cost & Cache:** `[Antigravity Companion](sidecar://agy-companion/proxy/)` → **Monitor** / **Usage**
