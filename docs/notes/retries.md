# Retries and stalled replies

Why: on Terminal-Bench (`muse-ember-1.1`, 15 trials) the only failure was one
model request that stalled for 600 s. forge reported `error decoding response
body` and stopped. The same task took under a minute in the other two runs.

## Comparison

Read from source on 2026-12-22, through a fetch agent. Gaps are listed, not filled.

| | Codex CLI | Gemini CLI | pi |
|---|---|---|---|
| Retried | 5xx and transport errors; 429 not at the request level | 429, 499, 5xx, network codes, broken streams | decided in `pi-ai` (not read) |
| Attempts | 4 request retries, 5 stream retries | 10 per request, 4 mid-stream | a `maxRetries` setting (default not read) |
| Backoff | 200 ms, doubling, ±10 % | 5 s doubling to 30 s, ±30 %; mid-stream 1, 2, 4 s | not read |
| `Retry-After` | honoured | only as a quota error's delay | not read |
| Silence | stream idle timeout, 300 s | none found | none found |
| Half-shown reply | no retraction found | UI is sent a `RETRY` event and discards it | failed attempt kept in history, left out of the model's view |

Sources:
[Codex defaults](https://raw.githubusercontent.com/openai/codex/main/codex-rs/model-provider-info/src/lib.rs),
[Codex request retry](https://raw.githubusercontent.com/openai/codex/main/codex-rs/codex-client/src/retry.rs),
[Codex stream retry](https://raw.githubusercontent.com/openai/codex/main/codex-rs/core/src/responses_retry.rs),
[Gemini `retry.ts`](https://raw.githubusercontent.com/google-gemini/gemini-cli/main/packages/core/src/utils/retry.ts),
[Gemini `geminiChat.ts`](https://raw.githubusercontent.com/google-gemini/gemini-cli/main/packages/core/src/core/geminiChat.ts),
[pi `agent-session.ts`](https://raw.githubusercontent.com/badlogic/pi-mono/main/packages/coding-agent/src/core/agent-session.ts).

## What forge does

- **The adapter notices silence.** A streamed reply fails after 300 s with no
  data, however long it has been running. A reply that is not streamed sends
  nothing until done, so it keeps a 600 s limit on the whole request.
- **The loop retries** `ProviderError::Transient`, three times, after 1, 2 and
  4 s. Each retry is an `error` event with `recoverable: true`, so the log shows
  it, and cancel and the time limit end the wait.
- **A half-shown reply is disowned** in that message. Only the final reply enters
  the history.

Rejected: retrying inside the adapter. Shorter, but the session log would never
show it, and each new adapter would have to write it again.

## Not done

- `Retry-After` is not read, and the waits have no jitter.
- Compaction and summary requests are not retried.
- A failed attempt reports no usage, so if the provider bills it, the recorded
  cost is too low.
- 300 s of an 840 s benchmark budget is a lot to lose to one stall. A shorter
  limit needs measured gaps between chunks, which we do not log.
