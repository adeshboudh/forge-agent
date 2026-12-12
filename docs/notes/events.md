# Event stream: how others do it

Read on 2026-12-12 from the `main` branch of each repository.

## Codex CLI (Rust)

`codex-rs/protocol/src/protocol.rs`: `Event { id, msg: EventMsg }`, where `EventMsg` is a serde
enum with `#[serde(tag = "type", rename_all = "snake_case")]`. The same type also derives a JSON
Schema and TypeScript bindings for non-Rust front ends. The envelope `id` correlates an event with
the submission that caused it. Variants are numerous and include separate begin, output-delta and
end events for command execution, plus renamed variants that keep `alias`es for old logs.

## pi (TypeScript)

`packages/agent/src/types.ts`: `AgentEvent` is a small discriminated union grouped by lifecycle:
agent, turn, message and tool execution, each with start and end (and `update` for streaming).
No envelope fields.

## Where they disagree

- **Envelope.** Codex correlates by submission id; pi has none. We carry `seq`, `ts` and `turn`
  because our log is also the source of session state after a crash.
- **Granularity.** pi reports lifecycle pairs; Codex reports many specific variants. We record
  facts (`tool.call`, `tool.result`), not UI phases.
- **Compatibility.** Codex needs aliases because old logs exist. Once users have session files,
  renaming a variant here needs the same care.
