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
