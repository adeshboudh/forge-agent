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

## Detached sessions, attach and cancel

`forge --detach` starts a copy of itself, the worker, and exits after printing the session id. The worker
calls `setsid()`, opens the session, serves `<id>.sock` and answers approvals from it, because it has no
terminal. There is no daemon: `ps`, `attach` and `cancel` find a session by its files. The parent waits until
the socket accepts a connection, which is what "started" means. A session can also finish before the parent
first looks, so a worker that is already gone counts as started when it exited 0, or 1 with a log. The worker
signals a real error by exit code 70, never by what it prints: its stderr, kept in `<id>.err`, also carries
notices that look just like errors.

The control socket (`session/control.rs`) takes one JSON line: approve a pending call by id, or cancel. An
answer can arrive before the session starts waiting, since the question is logged first, so early answers
are kept by call id. The socket is 0600 and removed when the session ends.

`forge attach <id>` replays the latest run and follows the log until it ends, reading only new bytes
(`session/follow.rs`). It remembers only where the last complete line ended: a version that held the unfinished
fragment could be fed a rewritten line after a resume cut it off, glue the two, and return an event that parsed
with the old line's timestamp. Attach answers approvals only when stdin is a terminal; a piped attach just
watches. Closing it never stops the session. `forge cancel <id>` sends the cancel message.

Not done, labeled: the log is polled every 100 ms rather than watched for changes; a PTY pane and keystrokes
for it wait for the terminal view, which exists so far only as a design sample; `.err` files are never cleaned
up; socket paths over about 100 bytes will not bind.

Still missing: `fsync`, and a way to pick a session without copying its id (prefix match, or "the latest here").
