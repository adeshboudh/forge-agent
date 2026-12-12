# Agent loop: how others do it

Read on 2026-12-12 from the `main` branch of each repository.

## pi

`packages/agent/src/agent-loop.ts`: an outer loop for queued user messages around an inner loop that
runs while there are tool calls. On abort, remaining calls get an "Operation aborted" result so none
is left unanswered. If the reply stopped on the output limit, every tool call in it is failed rather
than run, and the loop continues. Tools run sequentially or in parallel. Hooks can block a call.

## Gemini CLI

`packages/core/src/core/client.ts`: caps a request at 100 turns and also runs a loop-detection
service that watches for repeated behaviour.

## What we do

One loop, sequential calls, hard caps (30 turns, 100 calls), and pi's handling of aborted and
truncated calls. We have no loop detection: a model repeating itself stops only at a cap.
Nor queued user messages, parallel calls or retries.
