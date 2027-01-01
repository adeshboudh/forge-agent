# Background tasks (step 1) Implementation Plan

**Goal:** the agent can start a command that outlives its run, read its output from a file, and be told when it ends.

**Architecture:** one runner process per command (`forge --task <dir>`) owns the command and writes files in the session's
`artifacts/tasks/<id>/`. The state is read from those files. The loop turns ended tasks into `task.end` events; the
screen starts a run when a task ends and the agent is idle.

**Spec:** `docs/superpowers/specs/2027-01-01-background-tasks-design.md`

**Execution:** in this session, no sub-agents. No commits until the person asks.

## Global constraints

- At most 16 running tasks a session. Log renamed to `output.1.log` at 50 MB. 5 seconds between SIGTERM and the kill.
- At most 10 runs in a row that no person started. The last 20 lines go into `task.end`.
- The runner's environment has no credentials (it is started with `clean_env`).
- Nothing about the screen in the loop; nothing about the loop in the runner.

## Review focus

1. A to-do item's `check` run in the background must not count as passed when it merely started (`stale_check`).
2. Output that is not UTF-8, has no newline, or has escape codes must not break the event or the screen.
3. A command that ends at once, before anybody looked, is still reported.
4. A command that leaves children behind must not keep the task "running" for ever.
5. Two lookers testing the lock at the moment the runner takes it must not make the runner fail.

## Tasks

- [x] **1. Store and runner.** Create `src/tasks/mod.rs` (`Tasks::new(dir, forge)`, `start(Spec) -> Result<Task, String>`,
  `list() -> Vec<Task>`, `stop(id)`, `State::{Running, Ended(End), Lost}`) and `src/tasks/runner.rs` (`run(dir)`);
  `--task` in `main.rs`; `ProcessTree::ask` in `platform.rs`. Test: `tests/tasks.rs` with the real binary: whole log and
  exit code, outlives the starter, stop reaches children and a command that ignores SIGTERM, killed runner reads as lost,
  review points 2 to 5.
- [x] **2. Tools.** `bash` with `background` (only where `Tasks` is given), `stop_task`. Test: permission rules and plan mode
  apply; schema without the option elsewhere; `timeout_seconds` with it is refused.
- [x] **3. The loop.** `EventPayload::TaskEnd`, its message to the model, the running tasks in the reminder, `RunConfig.tasks`,
  `RunConfig.woken`, `stale_check`. Test: told once in the middle of a run; a woken run has no user message; a woken run with
  nothing to tell ends without asking the model; review point 1.
- [x] **4. The screen.** Step text, the end in the chat, count in the side panel, `/tasks`, waking, quitting. Test: page drawn;
  wakes once, not for a stopped task, not after 10.
- [x] **5. Docs.** `docs/notes/background-tasks.md`, COMMANDS, README, ARCHITECTURE section 10 and 12.1.
