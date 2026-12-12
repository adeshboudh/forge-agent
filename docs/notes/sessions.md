# Session persistence: how others do it

Read on 2026-12-12 from the `main` branch of each repository.

## pi

`packages/coding-agent/src/core/session-manager.ts`: JSONL with a header line. On load, lines that do
not parse are skipped, and if the file ends without a newline one is appended.

## Codex CLI

`codex-rs/rollout/src/recorder.rs`: JSONL. Before appending it ensures the file ends with a newline.
On load, a line that does not parse is logged, counted and skipped.

## What we do, and where we differ

Both keep the fragment and tolerate bad lines, so an old or damaged session still opens. We cut the
unfinished tail and treat a bad finished line as an error (ARCHITECTURE.md section 18: corrupted
session state fails loudly). The cost is that one corrupt line makes a session unopenable. Revisit
when resume ships and there are real sessions to protect.

State comes from the log plus an exclusive `flock` on `<id>.lock`, which the kernel releases however
the process dies. Neither file was checked for how these two handle concurrent writers.

Still missing: `fsync`, and repairing a history that ends with an unanswered `tool.call`, which
resume must do before sending it to a provider.
