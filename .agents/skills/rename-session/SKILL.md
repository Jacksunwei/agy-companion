---
name: rename-session
description: Rename the current Antigravity session to a concise title reflecting what the session is doing via ConversationService/UpdateConversation. Use when asked to rename or retitle the session, or once a session pivots from a slash command or generic start to concrete design, implementation, debugging, or PR review work. Don't use for renaming files, branches, PRs, or other conversations.
---

# Rename Session

Keep the current Antigravity conversation title aligned with the actual work in progress (for example, when a session opens with `/companion` and then pivots into a design or bug fix).

## Title Format

Use a short, scannable `<Kind>: <topic>` title (roughly 4–8 words, plain text, no trailing period):

| Work type | Example title |
| --- | --- |
| Design | `Design: Companion call-strip hover & overflow` |
| Feature | `Feat: Monitor subagent bar` |
| Bug fix | `Fix: Codex context window limit` |
| Debug / investigation | `Debug: Proxy port takeover hang` |
| PR review | `Review: #123 - call-strip overflow` |
| Chore / docs / release | `Chore: Add rename-session skill` |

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
