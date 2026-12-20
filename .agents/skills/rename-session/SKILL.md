---
name: rename-session
description: Rename the current Antigravity Desktop session via UpdateConversation when asked or when task scope shifts. Desktop-only (Jetski CLI uses jetski-rename-session).
---

# Rename Session

Keep the current Antigravity conversation title aligned with the actual work in progress (for example, when a session opens with `/companion` and then pivots into a design or bug fix).

## Title Format

Use `agyc: <3-4 words describing the work>` (plain text, no trailing period):

| Work type | Example title |
| --- | --- |
| Design | `agyc: Call-strip hover overflow` |
| Feature | `agyc: Monitor subagent bar` |
| Bug fix | `agyc: Codex context window fix` |
| Debug / investigation | `agyc: Proxy port takeover hang` |
| PR review | `agyc: Review PR #123 overflow` |
| Chore / docs / release | `agyc: Add session rename rule` |

Rename once the concrete task is clear (or again if the session pivots to a different topic). The call is idempotent.

## RPC Call

`ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and `ANTIGRAVITY_CONVERSATION_ID` are already set in the agent shell:

```bash
curl -sS -X POST \
  "http://$ANTIGRAVITY_LS_ADDRESS/product.v1.ConversationService/UpdateConversation" \
  -H "Content-Type: application/json" \
  -H "Connect-Protocol-Version: 1" \
  -H "x-antigravity-csrf-token: $ANTIGRAVITY_CSRF_TOKEN" \
  -d "$(python3 -c 'import json, os, sys; print(json.dumps({"conversationId": os.environ["ANTIGRAVITY_CONVERSATION_ID"], "annotations": {"title": sys.argv[1]}}))' "<Title>")"
```

- **Partial update:** `UpdateConversation` preserves unset `annotations` fields (`pinned`, `starred`, `tags`, `archived`).
- **Verify:** The response JSON contains `"annotations":{"title":"<Title>"}`.
- **Sandbox note:** If the local loopback request is blocked by the shell sandbox, rerun just this command outside the sandbox.
