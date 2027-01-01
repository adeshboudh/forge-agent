# Spec: background tasks (step 1 of 4)

Status: approved 2027-01-01. Items marked **(call)** are mine, not the person's.

## The whole plan

| Step | What | State |
|---|---|---|
| 1 | Background tasks: start, keep the output, list, stop, tell the agent when one ends | this document |
| 2 | Ctrl+B moves the running command to the background without starting it again | built 2027-01-01: `docs/notes/background-tasks.md` |
| 3 | Shell mode: the person runs a command with `!` | built 2027-01-01, before step 2, as the person asked: `docs/notes/shell-mode.md` |
| 4 | Monitor: chosen output lines of a task reach the agent as messages (CI, logs) | later |

Decided by the person for step 3, kept here so that it is not lost:

- While the shell is active, `!` stands where `❯` stands, and the command is typed after it.
- The agent never runs `sudo`, and never asks for it to work without a password. It asks the person to run the command.
  **(call)** This is enforced in code, in every mode, and covers `doas`, `su`, `pkexec`, `runas` and `gsudo` too. Until
  step 3 is built, `sudo` asks for approval as it does today.

## Intent

The agent starts something long, a ten minute test run say, and goes on working. The output is kept, so that the agent can
read it later to find out what went wrong.

## What is wrong today

- `bash` blocks the run until the command ends, and kills it after 600 seconds at most.
- Everything a command started dies with it, so a development server cannot be kept running.
- Output is written to a file only when it is longer than 6,000 bytes.
- Each message starts a new worker process, and a command cannot outlive its worker.

## Goals

- The agent starts a command in the background and gets its id and the path of its log at once.
- The whole output is on disk while the command runs.
- The agent is told when a task ends, without asking again and again.
- The person sees, reads and stops tasks in `/tasks`.
- Linux, macOS and Windows.

## Non-goals

- Typing into a task. Input is empty, as in `bash`.
- Surviving a restart of the computer.
- Starting tasks on a schedule.
- A `forge tasks` command outside the screen **(call)**.

## Approaches

1. **One small runner process per command.** Chosen by the person. It owns the command and writes the log. It survives the
   worker and the screen. Cost: more processes, and files that say what is running.
2. **Keep the worker alive.** Less code. A crash of the worker kills every task, and a worker would no longer mean "a run
   is going on", which the session states are built on.
3. **One daemon for all tasks.** ARCHITECTURE.md section 12.1 already rejects a daemon: its own life cycle, and one
   failure that hits everything.

Telling the agent: Codex lets the model ask for news with an empty `write_stdin`, and each question costs a model call.
We tell the agent instead.

## Design

### The runner

`forge --task <folder>`, an internal option like `--worker`. It is started the way a worker is, and leaves the terminal's
session, so closing the terminal does not end it. It starts the command with the same shell, folder, environment without
credentials, and confinement as `bash`.

Files, in `<session>/artifacts/tasks/`, which `read_file` and `grep` may already read:

| File | Content |
|---|---|
| `t1/task.json` | command, folder, when it started |
| `t1/output.log` | everything it prints, errors included, as it comes |
| `t1/end.json` | exit code, when, and whether it was stopped |
| `t1/lock` | held by the runner while it lives |

State is computed, never stored, as for sessions: lock held means running; `end.json` means ended; neither means lost (a
crash or a restart). The runner also listens on a socket, as a worker does, for one request: stop.

- No time limit. A development server is supposed to run on.
- **(call)** At most 16 running tasks in a session.
- **(call)** At 50 MB the log is renamed to `output.1.log` and a new one is started. The newest 50 MB are always there,
  since an error is usually at the end.
- Stopping asks first (SIGTERM), then kills the whole process tree after 5 seconds. Windows has no such request, so it
  kills at once.

### What the agent gets

- `bash` takes `background: true`. The same permission check as for any command comes first. Plan mode refuses it.
  `timeout_seconds` cannot be combined with it. The result is the id and the path of the log.
- A new tool, `stop_task`, with an id. It asks no question: it reaches only tasks of its own session.
- No tool to read or to list. The log is a file, and the late reminder names the tasks that are running.
- **(call)** Not offered to sub-agents or in a run without the screen. There, nobody would hear that a task ended.

### When a task ends

A new event, `task.end`: id, command, exit code, duration, log path and the last 20 lines. The model reads it as a message
from forge that says the output is data, not instructions. Only the worker writes to the log of a session, so:

- **A run is going on:** the worker looks for ended tasks at the start of each turn and writes the event.
- **The agent is idle and the screen is open:** the screen starts a run for it, in the current mode. Tasks that ended
  together share one run.
- **The screen is closed:** nothing starts **(call)**. With nobody there, it would spend money and could get no approval.
  The agent hears of it with the next message.

**(call)** After 10 such runs in a row without a message from the person, forge stops starting them and says so. Otherwise
a task that starts a task could spend money all night.

A task that the person or the agent stopped does not start a run.

### What the person sees

```
● cargo test --all            in the background as t1        the step in the chat
● t1 ended: cargo test --all  exit code 101, 9m 48s          when it ends

 Tasks                                                       /tasks, in the main pane
 ❯ ● t2  npm run dev          running    12m
   ● t1  cargo test --all     failed    9m48s
 Enter log · x stop · Esc back
```

- The side panel shows how many are running.
- Esc stops the run, not the tasks.
- Quitting with Ctrl+C leaves them running and says so. "Stop the agent and quit" (Ctrl+K) stops them too **(call)**.
- `/tasks` lists every session of this folder, so a task left behind can be found.

## What this touches

`tools/bash.rs` (the new option; `supervise` stays for hooks and short commands), a new `tasks` module and `stop_task`
tool, `detach.rs` (starting a process that outlives us), `agent/events.rs`, `agent/context.rs`, `agent/reminders.rs`, the
loop (looking for ended tasks), and the screen. The loop holds the `Tasks` value itself. A trait was
planned, but there is one implementation, and the tests use it with the real runner.

## Known limits

- NAIVE: in step 1, only background commands have a runner. In step 2 every `bash` command gets one, since a command that
  already belongs to the worker cannot change its owner. That costs one more process per command, to be measured then.
- A task that changes files after its run has ended is not covered by `/undo` of that run.
- Output may hold secrets. It is a private file, but the agent can read it, and then the model provider has it.
- Logs are never cleaned up, like the other files of a session.

## Tests

- A task outlives the worker that started it, and its log is complete.
- Stopping kills what the command started too. A command that ignores SIGTERM is killed.
- A runner that is killed leaves a task that reads as lost, not as running.
- The end is told once: in the middle of a run, when idle, and after the screen was closed.
- Plan mode and a `deny` rule stop a background command as they stop any other.
- The tenth run in a row is the last one.
- Windows: GitHub only builds forge for it and runs no tests. So the Windows half is compiled but unproven until somebody
  runs the tests there, and the notes must say so.

## Open for step 3

forge had built-in terminals until December 2026. They were removed: about 4,000 lines, mostly a screen emulator, for
something the agent did not need (`notes/pty-pane.md`). Here the person types, not the agent, so the reason has changed,
but the cost has not. The cheaper way is to lend the real terminal to the command and take it back afterwards, as `git
commit` does with an editor. `sudo`, `ssh` and `vim` then work with no emulator. This is decided in step 3.
