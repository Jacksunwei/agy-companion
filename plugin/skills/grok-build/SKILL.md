---
name: grok-build
description: Delegate a task to the local Grok Build sub-agent through Antigravity Companion. Invoke as /grok-build <task>.
---

# Delegate to Grok Build

When invoked as `/grok-build <task>`, delegate the task to the local **Grok Build** sub-agent through the Antigravity Companion `delegate` MCP tool (`mcp_agy-companion_agent_delegate`; if lazy-loaded, call `call_mcp_tool` with `ServerName: "agy-companion_agent"` and `ToolName: "delegate"`).

Instructions:

1. Pass `agent: "grok-build"`.
2. Use the text after `/grok-build` as `prompt`. If no task was provided, ask the user what to send to Grok Build instead of calling the tool.
3. Pass `cwd` as an absolute path (or `~/...`). Use the active workspace root by default; if the user names another local repository, worktree, or directory, pass that path as `cwd` instead.
4. Use `mode: "plan"` for explanations, code reviews, and read-only investigations. Use `mode: "agent"` when the user asks to edit files, apply fixes, or run commands.
5. Pass `model` or `reasoning_effort` (`"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`) only if the user explicitly requests an override; otherwise omit them to use configured defaults.
6. Always pass `conversation_id` from `<user_information>` when available so this conversation (or sub-agent) gets its own isolated Grok Build session. Omit `session_id` on follow-up `/grok-build` calls so that session is reused automatically. Pass `new_session: true` only when the user asks to start a fresh session (or pass a distinct `session_id` when running an independent parallel thread).
7. Do not solve the task yourself or edit files with other tools; relay Grok Build's response back to the user.
8. If the tool fails to start or returns an error (disabled, unconfigured, missing runtime, invalid `cwd`, or another task already running on that session), report the exact error message back to the user so they know why it failed; if disabled, unconfigured, or missing its runtime, direct them to **Settings → Agent providers** in Antigravity Companion. Never ask for or print API keys or credentials.
