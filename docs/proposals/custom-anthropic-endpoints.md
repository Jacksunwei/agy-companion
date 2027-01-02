---
status: proposed
---

# Custom Anthropic Messages Endpoints

**Status:** Proposed; implementation not started  
**Owner:** Companion maintainers

## Problem

Custom endpoints currently use OpenAI Chat Completions (`/chat/completions`). Gateways that expose only the Anthropic Messages API cannot be configured directly, even though Companion already has a reusable Gemini ↔ Anthropic Messages adapter for OpenCode Go.

## Proposal

Add an explicit protocol selector to each custom endpoint:

- `openai_chat_completions` (default for existing config; preserves current behavior)
- `anthropic_messages`

For Anthropic endpoints, normalize the configured base URL and send requests to `POST /v1/messages` (or the provider's preserved path prefix plus `/v1/messages`). Send the stored key using `x-api-key` and the required `anthropic-version` header; do not send an OpenAI `Authorization: Bearer` header.

Reuse the existing Anthropic Messages translator and SSE implementation. Add a custom Anthropic dialect that resolves the existing endpoint/model routing slug and reads credentials from the existing owner-only custom endpoint auth store. Keep redirects disabled and retain existing HTTPS-only remote URL validation.

## Model setup and UI

Anthropic does not define a generally available model-discovery endpoint. The endpoint editor should therefore allow manual model IDs and display names for this protocol, without probing OpenAI `/models`. Keep OpenAI discovery and capability controls unchanged. For Anthropic, hide or disable OpenAI-only request options and show the `/v1/messages` protocol clearly. A successful save must not imply that model access was verified; the first actual request can still return provider auth, permission, quota, or model-not-found errors.

## Compatibility

- Existing config files without a protocol field deserialize as `openai_chat_completions`.
- Existing OpenAI endpoint IDs, model slugs, credential files, and API behavior remain unchanged.
- Keep one credential file per endpoint and existing redaction/permission guarantees.
- Do not add an Anthropic preset until its official/default base URL and credential expectations are clearly defined; the initial feature is protocol support for user-provided endpoints.

## Security and privacy

- Store keys only in the existing `auth/custom-<id>.json` path with existing `0700`/`0600` protections.
- Never return or log keys, prompts, tool payloads, or completions. Preserve the zero-retention charter.
- Reject remote plaintext HTTP, URL userinfo, unsafe paths, and redirects as for current custom endpoints.
- Mark `x-api-key` sensitive in the HTTP client and ensure all error paths remain sanitized.
- Keep model IDs and provider attribution in usage records; never add request content.

## Acceptance criteria

1. Legacy endpoint configs load and behave exactly as OpenAI Chat Completions endpoints.
2. The UI can create/edit an Anthropic Messages endpoint and add manual model IDs without calling `/models`.
3. Non-streaming and streaming requests reach `/v1/messages` with the Anthropic auth/version headers and correctly translated tools, images, responses, errors, and usage.
4. Multi-turn tool calls and Claude thinking/signature handling preserve the existing adapter's safety and translation behavior.
5. Tests cover protocol selection, default migration, URL/path handling, auth header redaction, streaming/unary translation, tool round trips, and sanitized 401/403/429 errors.
6. Existing OpenAI custom endpoint tests remain green; `./scripts/agent_check.sh` passes.

## Open questions for maintainers

- Should the protocol value be named `anthropic_messages` or `anthropic` in persisted config and UI?
- Should custom Anthropic endpoints expose only manually configured models in v1, or should Companion support an optional non-standard `GET /v1/models` discovery mode?
- Should the endpoint test button perform a billable minimal Messages request when a model ID is configured, or validate only URL/configuration and defer access validation until first use?
