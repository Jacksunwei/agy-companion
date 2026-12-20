---
name: lead-worker
description: Coordinate cross-session Frontier Lead and cheap/fast Worker collaboration to save frontier quota and tokens via @[conversation:...], CreateConversation, or invoke_subagent, with task/evidence contracts, read-only adversarial audits, and quota failover.
---

# Lead–Worker Collaboration (`/lead-worker`)

Pair an expensive **Frontier Lead** (planning, decomposition, adversarial audit, final judgment) with a **Cheap/Fast Worker** (implementation, test execution, log crunching, retries) across isolated sessions or subagents.

---

## 1. Break-Even Gate & Anti-CUJs

Stay **single-session** (do **not** split) when any of these apply:
- Task takes `< ~15–20` turns or touches `1–3` files with a known edit.
- No automated verification oracle exists (pure exploration, open-ended Q&A, subjective copy).
- Requirements are un-specced — *prototype and align with the user in Frontier Lead first, then delegate*.
- Target workspace is in a different repository/project (`metadata.projectId` mismatch).
- Task involves `C1`/`C3` secret setup or host config (`~/.gemini/config/config.json`) — handle directly in-session via **Settings** or CLI, never pass keys or tokens between sessions.

---

## 2. Topology Routing (3 Paths)

Choose the lightest path that matches the runtime and task duration:

| Path | When to Use | Transport & Persistence |
| --- | --- | --- |
| **A — Paired Persistent Worker** | User already tagged/opened a Worker (`@[conversation:"..."]` or UUID) | `ListConversations` + `GetConversation` + `send_message` (optional `/swarm` inside Worker) |
| **B — Auto-Spawned Persistent Worker** | Antigravity Desktop (`$ANTIGRAVITY_LS_ADDRESS` & `$ANTIGRAVITY_PROJECT_ID` non-empty); multi-hour / heavy-test work | `GetCascadeModelConfigData` → `CreateConversation` + `send_message` (optional `/swarm` inside Worker) |
| **C — Bounded Subagent / `agy` CLI** | Bounded (`< ~1h`) single-workspace task, folderless chat, or `agy` CLI without Desktop LS | `invoke_subagent` + `send_message`, or git-worktree + `HANDOFF.md` pairing via `agy-companion models --json` |

### Path A: Paired Persistent Worker
1. If given a title via `@[conversation:"..."]`, resolve title → UUID with `ListConversations` (filtered by `projectId`; ask the user if multiple matches are ambiguous).
2. **Same-Project Pre-Flight:** Call `GetConversation` and confirm `metadata.projectId == $ANTIGRAVITY_PROJECT_ID` before sending `[TASK T-001]`. Stop and inform the user on mismatch.

### Path B: Auto-Spawned Persistent Worker (Desktop App)
- **Fail-closed project guard:** Require non-empty `$ANTIGRAVITY_LS_ADDRESS` and `$ANTIGRAVITY_PROJECT_ID`. If `$ANTIGRAVITY_PROJECT_ID` is empty/unset (folderless chat), **never** send `"projectId": ""` to `CreateConversation` — fail closed to **Path C** (`invoke_subagent`) or file-based workspace handoff.
- **Split LS RPC & CSRF header contract:**
  - Model discovery: `POST http://$ANTIGRAVITY_LS_ADDRESS/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData`
    Headers: `Content-Type: application/json`, `x-codeium-csrf-token: $ANTIGRAVITY_CSRF_TOKEN`
  - Conversation lifecycle: `POST http://$ANTIGRAVITY_LS_ADDRESS/product.v1.ConversationService/{CreateConversation,GetConversation,ListConversations}`
    Headers: `Content-Type: application/json`, `Connect-Protocol-Version: 1`, `x-antigravity-csrf-token: $ANTIGRAVITY_CSRF_TOKEN`
- **Model selection rules (`clientModelConfigs`):**
  - Always query `GetCascadeModelConfigData` first. Treat `quotaInfo.remainingFraction == 0` OR `quotaInfo.resetTime` present without `remainingFraction` as exhausted.
  - Allow enabled BYOM `companion/*` or `gemini-api://*` entries when `quotaInfo` is absent.
  - Pass the resolved `modelId` (e.g., `companion/deepseek-v4.1-flash-high`) or `modelOrAlias.model` (`MODEL_PLACEHOLDER_M...`) as the `CreateConversation` `"model"` field (with `"prompt": [{"text": "..."}]`) — **never** pass raw display `label` (`400 invalid_argument`) or unverified routing slugs (silently falls back to built-in `flash`).
- **Sandbox & startup rules:**
  - If a sandboxed shell blocks loopback HTTP (`"Port ... not allowed for HTTP"`, `403`, or refused), rerun **only** the LS RPC call outside the sandbox.
  - If `CreateConversation` returns `RUN_STATE_IDLE` immediately without executing `[TASK T-001]`, resend `[TASK T-001]` via `send_message` (`ConversationService` has no `SendMessage` RPC).

**macOS / Linux (`curl` + `python3`)**:
```bash
# 0. Fail closed when folderless
test -n "${ANTIGRAVITY_PROJECT_ID:-}" || { echo "ANTIGRAVITY_PROJECT_ID unset" >&2; exit 1; }

# 1. Discover non-exhausted cheap worker model (run outside sandbox if loopback HTTP is blocked)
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

# 2. Spawn persistent Worker in the same project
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
# 0. Fail closed when folderless
if (-not $env:ANTIGRAVITY_PROJECT_ID) { throw "ANTIGRAVITY_PROJECT_ID unset" }

# 1. Discover non-exhausted cheap worker model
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

# 2. Spawn persistent Worker in the same project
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

### Path C: Bounded Subagent & `agy` CLI Fallback
- Launch `invoke_subagent` with an explicit `Role`, `Workspace` (`branch`/`share` when parallel edits must not collide), and `[TASK T-001]`, then coordinate via `send_message`.
- Inside `agy` CLI (where Desktop LS `ConversationService` and cross-session `send_message` are unavailable), use `invoke_subagent` or git-worktree + `HANDOFF.md` pairing.
- `agy-companion models --json` emits Gemini, Ollama Cloud, Local Ollama, OpenRouter, and OpenCode Go (**not** OpenAI Codex, which is Desktop-only). When `modelProvider` is `"gemini"`, `agy` CLI requires non-empty `GEMINI_API_KEY` + `GOOGLE_GEMINI_BASE_URL` or `customModelsConfig`.

---

## 3. Role Tiers & Dynamic Model Discovery

Never hardcode a single vendor model across environments. Resolve tiers dynamically:
- **Frontier Lead:** Active session's frontier reasoning model (`GPT-6.3 Astra`, `Claude Opus 5.5` / `Sonnet 5.5`, `Gemini 4 Neon` / `Hydrogen` / `Carbon`, etc.).
- **Cheap/Fast Worker:** Configured high-throughput coding/test model (`DeepSeek V4.1 Flash` via OpenCode Go / Ollama Cloud / OpenRouter, `GLM-5.3` / `5.4`, `Kimi K3.1 Pro`, `Local Ollama`, or `Helium` / `flash`), discovered via:
  1. `GetCascadeModelConfigData` (`clientModelConfigs`) for Path B.
  2. `invoke_subagent` `Model` enum for Path C.
  3. `swarm(action="models")` inside `/swarm`-capable Workers.
  4. `agy-companion models --json` in `agy` CLI workflows.

---

## 4. Lead ↔ Worker Protocol & Templates

### `[TASK T-XXX]` Contract (Lead → Worker)
```markdown
[TASK T-001] <short title>
Scope: <concrete deliverable + non-goals>
Workspace/Branch: <abs worktree path> | branch <name> (base <SHA>)
Owned Files: <disjoint globs/paths — edit nothing else>
Exclusive Locks: <e.g., LOCK:cargo-target, LOCK:unity-editor, or none>
Acceptance Criteria: <exact test/build commands + expected pass signal>
Publish Policy: NO-PUBLISH (never commit/push/open PR/launch GUI apps unless explicitly authorized)
```

### Handshake, Waiting & Heartbeat Rules
- **`[ACK T-XXX]`-before-wait:** Worker must reply `[ACK T-XXX]` echoing `Workspace/Branch`, `Owned Files`, and `Exclusive Locks` before Lead sends any `"follow-up to T-XXX"`. If Worker receives a follow-up for an unknown ID, it must reply `[MISSING T-XXX]`.
- **No `swarm_wait` on user turns:** Never call `swarm_wait` in a turn replying to the human user.
- **Zero-Poll Waiting:** Do **not** poll `transcript.jsonl` in a loop while Worker is running; wait reactively for `send_message`. Use `GetConversation` + `transcript.jsonl` tail **only** for stall or restart diagnostics.
- **`[PROGRESS T-XXX]` heartbeats:** Worker emits a 2-line `[PROGRESS T-XXX]` message for any phase exceeding `2 min` (`step`, `elapsed`, `next check`).

### `[EVIDENCE T-XXX]` Report (Worker → Lead)
```markdown
[EVIDENCE T-XXX]
Status: READY_FOR_AUDIT | BLOCKED
Workspace: <path> | branch <name> | base <SHA> | head <SHA> | dirty: <yes/no>
Modified Files: <path> (<git hash-object / diff stat>)
Artifacts & SHA-256: <abs path> — <64-hex SHA-256>
Commands & Raw Counts: `<exact cmd>` -> exit <N>, passed=<P> failed=<F> skipped=<S>
Full-Dataset Metrics: <100% of rows/cases checked, min/max/p95, zero cherry-picking>
Caveats: <known gaps, lock state, or "none">
```

---

## 5. Frontier Adversarial Audit (`[HOLD]` / `[PASS]`)

Lead audits Worker output adversarially before accepting:
1. **Never edit Worker's active worktree during audit.** Inspect read-only via `git -C <worktree> status`, `git -C <worktree> diff <base>..HEAD`, `git -C <worktree> archive`, or an isolated snapshot copy (`cp -R` on Unix / `Copy-Item -Recurse` in PowerShell; `rsync` optional on Unix).
2. **Cross-platform SHA-256 verification:** Recompute artifact hashes and compare byte-for-byte against `[EVIDENCE T-XXX]`:
   - macOS: `shasum -a 256 <file>`
   - Linux: `sha256sum <file>`
   - Windows PowerShell: `Get-FileHash -Algorithm SHA256 <file>`
3. **Test-integrity diff:** Inspect every test edit for `Assert.Pass()` / early returns, tolerance inflation, vacuous/empty inputs, skipped/deleted assertions, or render/layer desync.
4. **Independent minimal probe + 100% raw-row recompute:** Run an independent minimal verification check and recompute summary metrics over 100% of raw CSV/log rows instead of trusting Worker averages.
5. **Binary verdict:**
   - `[HOLD T-XXX]` — list numbered defects, exact failing evidence, and required proof to clear.
   - `[PASS T-XXX]` — confirm checks passed and state next milestone or handoff.

---

## 6. Quota Failover & Server Restart Recovery

- **Worker `429` / Quota Exhaustion (3 options, fastest first):**
  1. In-place `/swarm` hot-swap: `swarm(action="models")` → `swarm(action="model", ...)` onto another configured cheap model.
  2. Switch the model in the active Worker's UI model picker and resend `[TASK T-XXX]` resume context.
  3. Spawn a replacement Worker via `CreateConversation` pointed at the **same** worktree/branch and send `[TASK T-XXX]` + current `HEAD` SHA.
- **Lead `429` / Context Exhaustion (`HANDOFF.md`):**
  - Maintain a compact checkpoint outside the repo worktree at:
    - macOS/Linux: `~/.gemini/antigravity/brain/$ANTIGRAVITY_CONVERSATION_ID/HANDOFF.md`
    - Windows: `%USERPROFILE%\.gemini\antigravity\brain\%ANTIGRAVITY_CONVERSATION_ID%\HANDOFF.md`
  - **Never** write relative `brain/` inside a repo worktree.
  - **Charter `C1`/`C3` strict rule:** Include **zero** plaintext API keys, OAuth tokens, `$ANTIGRAVITY_CSRF_TOKEN`, or raw prompt logs. Record only Worker ID, `projectId`, worktree/branch/base/HEAD, active `T-XXX` state, `LOCK:*` holders, and next action so a failover Lead resumes in 1 turn.
- **Server Restart Recovery:** Run `GetConversation` + `git -C <worktree> status` + `@monitor resume` (when used), and confirm Worker `[ACK T-XXX]` / last `[PROGRESS T-XXX]` before issuing follow-up tasks.

---

## 7. Mandatory User UX Outputs

### Kickoff Summary (Emit Immediately After Routing)
- **Worker:** title & conversation ID (or subagent role/ID)
- **Model & Provider:** resolved model ID and provider
- **Project Isolation:** `projectId` match confirmed (`Path A`/`B`) or bounded workspace mode (`Path C`)
- **Workspace:** active worktree path & branch (`Publish Policy: NO-PUBLISH`)
- **Tracking tip:** Open `[Antigravity Companion](sidecar://agy-companion/proxy/)` — check **Monitor** on each active session and **Usage** (`Provider` / `Project` / `Model`) for cross-session token and cost savings. *(Do not expect Path B `CreateConversation` sessions to roll up automatically into **Monitor → Overall usage**.)*

### "Where to Review" Footer (Emit on Completion / Handoff)
- **Main workspace:** `<path>` (state, e.g., clean on `main`)
- **Active worktree:** `<path>` | branch `<name>`
- **Commits / Diff:** `<base>..<head>` + `git diff --stat` summary
- **PR URL:** `<url>` *(only if explicitly authorized by user)*
- **Artifacts:** `<paths + SHA-256>`
- **Cost & Cache:** `[Antigravity Companion](sidecar://agy-companion/proxy/)` → **Monitor** (active session) / **Usage** (`Provider` / `Project` / `Model`)
