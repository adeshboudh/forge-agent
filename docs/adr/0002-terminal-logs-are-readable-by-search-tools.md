---
status: accepted
---

# Terminal output is kept in a log the search tools may read

A model is shown at most 20,000 bytes of a terminal's output per call, so the start of a long build is gone from what it can see, and without a copy it is gone for good. Every terminal now writes the lines it has finished printing to a log under the session's `artifacts/` folder, and `grep` and `read_file` may read there. This is the one place outside the workspace those tools reach, and it is not new: bash already saves its long output there and `resolve_for_read` already allows it. What changes is that a **folder** inside it may be named too, so one `grep` can search every segment of a terminal's log.

The log is a rolling window, not an archive. A segment closes at 25 MiB or one hour, is deleted once its newest line is more than 12 hours old, and a terminal's logs together stay under 50 MiB. Everything goes when the session ends; a crashed session's logs go when any session next starts. There is no timer: the sweep runs when a segment closes and when the model looks at the terminal.

## Considered options

- **Inside the project** (`<project>/.forge/terminals/`): the search tools work unchanged and the path policy is untouched. But it litters the repository, and program output (which can hold secrets) would sit where `git add .` can commit it.
- **The session folder, readable by the search tools** (chosen): the repository stays clean, the files are owner-only, and the exception is one function in the one module that already decides these things, with the checks it already had (canonical paths on both sides, so `..` and links cannot lead out) and tests for the new case.
- **A new `pty_search` tool that reads logs by terminal number:** no change to the path policy, but it reimplements `grep`, and the model would have two search tools to choose between.

Rejected for the log file itself: one big file trimmed from the front, because cutting by age would rewrite the file on every cut; segments make age a matter of deleting whole files.

## Consequences

- The exception is read-only. `resolve_for_write` never sees the artifacts folder, and a test says so.
- `find_files` and `list_directory` do not use the exception. The reply names the log folder and `grep` searches it, so they were not needed.
- The log lags the live screen by up to one screen, because a line is written when it scrolls off; the reply always shows the live screen. It holds finished text only, never a full-screen program's picture.
- A log that cannot be written never stops the terminal: the model is told once, and the terminal carries on.
- The numbers are constants in `termlog.rs`, not settings. Changing the window means changing a constant.
- A session that crashes leaves its logs until some session starts. A machine that never starts forge again keeps them.
