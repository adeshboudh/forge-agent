# Conversation format: how others do it

Read on 2026-12-12 from the `main` branch of each repository.

## pi

`packages/ai/src/types.ts`: four message roles. An assistant message holds an ordered array of
text, thinking and tool-call blocks. A tool call whose argument text was not valid JSON carries
`argumentsError`, and validation then fails with it. Provider-specific fields (for example
`thoughtSignature`) sit on the shared types.

## Codex CLI

`codex-rs/protocol/src/models.rs`: history is a flat list of `ResponseItem` variants. Messages,
reasoning and tool calls are separate items, linked by `call_id`.

## What we do

Four roles, with `text` and `tool_calls` side by side in the assistant message. It is the easiest
to read and matches OpenAI-compatible APIs, our first adapter. It loses the order between text and
calls, which both systems above keep. Malformed arguments arrive as a JSON string and fail
validation, so no extra field is needed.

## Meta Model API (read 2026-12-12)

From [chat completions](https://dev.meta.ai/docs/protocols/chat-completions),
[tool calling](https://dev.meta.ai/docs/tool-calling), [errors](https://dev.meta.ai/docs/error-handling)
and [pricing](https://dev.meta.ai/docs/pricing-rate-limits).

- Base URL `https://api.meta.ai/v1`, bearer key, conventionally `MODEL_API_KEY`.
- Tool arguments are a JSON string, not validated against the schema. `tool_choice` supports only `auto`.
- Chat Completions does not carry reasoning between turns. The Responses API does, and Meta
  recommends it for tool loops. We started with Chat Completions because it also serves other
  OpenAI-compatible servers. Responses is the likely next adapter.
- Contributor models cost far less and allow Meta to train on the content sent and returned.
  Standard models do not. Contributor limit: 150 requests a minute.
- 429, 500 and 503 are retryable; a 504 should not simply be retried. We do not retry yet.

## Streaming (built 2026-12-14)

The request adds `stream: true` and `stream_options.include_usage`. The reply is server-sent events,
one JSON chunk per `data:` line. Text comes in pieces; tool calls come as fragments keyed by `index`,
with `id` and `name` first and `arguments` spread over later chunks.

A dropped connection looks like a short reply, so a stream with no `finish_reason` is an error and
none of its tool calls run. Deltas are for display only and are not written to the session log.

