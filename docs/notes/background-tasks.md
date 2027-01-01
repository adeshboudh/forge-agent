# Background tasks

Built 2027-01-01. Step 1 of 4; the spec is `docs/superpowers/specs/2027-01-01-background-tasks-design.md`.
Code: `src/tasks/` (store and runner), `src/tools/bash.rs` (`BashOrTask`), `src/tools/stop_task.rs`, `src/tui/tasks.rs`.

## The problem

`bash` blocks the run until the command ends and kills it after 600 seconds at most. A ten minute test run stops all other
work, and a development server cannot be kept running. The reason is ownership: the command is a child of the worker, and a
worker lives for one message.

## How others do it

| | Who owns the command | How the model learns that it ended |
|---|---|---|
| Claude Code | the program itself; tasks are cleaned up when it exits | it is told |
| Codex (`codex-rs/core/src/unified_exec/mod.rs`) | the program itself, 64 processes, 1 MiB of output kept | it asks, with an empty `write_stdin` |
| forge | one small runner process per command | it is told |

Sources: code.claude.com/docs/en/interactive-mode and tools-reference, and the Codex file above.

Asking costs a model call for each question, and the answer is mostly "not yet". Telling costs one call. Both others stay
alive between messages, so they can own the command. A forge worker does not, hence the runner.

Rejected: keeping the worker alive while tasks run. "A worker holds the lock" means "a run is going on" everywhere else
(`forge ps`, resuming, the screen), and a crash would take every task with it.

## How it works

`forge --task <folder>` is the runner. In Python terms: `subprocess.Popen(..., start_new_session=True)` of a small script
that runs the real command, writes its output to a file, and writes its exit code to another.

State is never stored, only computed from files, as for sessions:

| Files in `<session>/artifacts/tasks/t1/` | State |
|---|---|
| `lock` is held | running |
| `end.json` exists | ended, with an exit code or "stopped" |
| neither | lost: the runner was killed or the computer restarted |

The kernel frees a lock when its holder dies, however it dies. A file that says `"running"` would go on saying so.

When a task ends, one event is written, `task.end`, and the model reads it as a message from forge with the last 20 lines.
Only a worker writes to a session's log, so the runner does not: the worker looks for ended tasks at the start of each
turn. If the agent is idle and the screen is open, the screen starts a run (`--resume <id> --woken`) that has no
`user.message`, because the person said nothing.

## Ctrl+B

A process cannot be handed to another parent later. So every command gets its runner from the start, and what changes is
only who waits:

| | Before Ctrl+B | After |
|---|---|---|
| Files | `task.json` names the call | and a file `background` exists |
| The call | waits for `end.json` | returns "Moved to the background by the user as t1" |
| If the worker dies | the command dies too | it goes on |
| Time limit | as asked, 120 s if not | none |
| When it ends | the result of the call, and the folder is removed | `task.end`, as for any task |

"The worker dies" is noticed through a pipe: the runner's input is connected to the worker, and the system closes it
however the worker ends. A message on the control socket was the alternative to the file `background`; the file needs no
new request, and is still right after a crash.

A moved test run has not passed. The reminders know the result by its first words and wait for the exit code.

## Things that are easy to get wrong

- **A check that was only started has not passed.** `bash` answers "started" with success, so a to-do item with the check
  `cargo test` could be marked done before the tests ran. Only the exit code in `task.end` counts, and only if no file
  was edited since the start, as the tests may have read the old file.
- **Looking at a lock takes it for a moment.** A reader that tries the lock can make the runner believe that somebody has
  it. So the runner tries again, and writes "held" into the file once it has it.
- **The pipe stays open when a child of the command lives on.** Waiting for its end would keep the task "running" for as
  long as that child lives. The runner waits for the command, then at most one second for the rest of the output.
- **A task that starts a task** could go on all night, each step a paid call. After 10 wake-ups without a message from the
  person, forge waits for one.
- **An interrupted run is not woken.** Whoever pressed Esc wants to say something first.

## Limits

- Every `bash` command of an agent with a screen costs one more process, the runner. Without a screen it does not.
- NAIVE: the screen looks at the task folders once a second instead of watching them for changes.
- NAIVE: the waiting call looks at the files every 10 ms, and the chat reads the end of the log ten times a second.
- Nothing wakes an agent whose screen is closed. It hears of the task with the next message.
- `/undo` does not cover files that a task changed after its run ended.
- Logs are never cleaned up. One task keeps 50 to 100 MB at most.
- **Windows is compiled but unproven.** `tests/tasks.rs` is for Unix, and GitHub only builds the Windows program. Stopping
  there kills at once, as there is no polite request.
