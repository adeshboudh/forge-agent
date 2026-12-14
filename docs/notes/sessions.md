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

Resume (`forge --resume <id>`) reopens the log, and every run begins by answering any `tool.call` that
has no result (`session/repair.rs`), because providers reject such a history. It never reruns the call
(at-most-once): a call whose approval was pending or declined is reported as not run, any other as
"may have run, check before repeating". The answer is appended to the log, not patched in when the
prompt is built, so a replay shows what the model was told. Not checked: how pi or Codex treat a dangling
call.

A session is refused from any directory other than the one its latest run started in.

`forge ps` lists every session from its files (`session/list.rs`), newest first: id, state, age, the latest
run's prompt and directory. It reads each log in full on every call, with no index, so the files stay the one
source of truth. A corrupt log shows as an `unreadable` row and does not hide the others. Prompts and
directories come from old sessions, so they are stripped of control and direction-changing characters before
printing.

Still missing: `fsync`, and a way to pick a session without copying its id (prefix match, or "the latest here").
