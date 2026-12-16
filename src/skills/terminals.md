---
name: terminals
description: How to run interactive or long-running programs in a real terminal (pty_start, pty_write, pty_close) - REPLs, dev servers, vim, less - and how to search a terminal's log after its output scrolled away.
---

# Terminals

## bash or a terminal?

Use `bash` for a command that runs and finishes. Use `pty_start` when the program needs a terminal, asks questions, or keeps running: a REPL, an installer, a dev server, a test watcher, `vim`, `less`.

## The three calls

- `pty_start {command, wait_ms}` runs `command` in the workspace and returns what it printed. If it is still running the reply says `running` and gives a number. A command that finishes at once has no number to keep.
- `pty_write {id, text, keys, wait_ms}` types `text` (end a line with `\n`), then presses `keys` by name, then returns what is new. With neither it only reads, which is how you wait for a slow program. It asks for approval like `bash` does: typing into a shell can run anything.
- `pty_close {id}` ends the program and everything it started. Do it when you are done: at most 8 terminals are open at once.

`wait_ms` is how long to wait for output: 2000 by default, 30000 at most. A call returns sooner when the program exits or goes quiet. `(no new output)` does not mean the program is finished; read again, or look at `running` in the first line.

## What you see

The terminal is always 24 rows by 80 columns, with no colour, pagers turned off and UTF-8 text. Each reply shows what is new since you last looked, as a person would read it: a progress bar that redraws arrives as its final state, not as a hundred lines.

Keys, by name: Enter, Tab, Esc, Backspace, Delete, Up, Down, Left, Right, Home, End, PageUp, PageDown, F1 to F12, and Ctrl-<letter> such as Ctrl-C. An unknown name is refused before anything is typed. `text` is for characters; do not put `\x1b` or `^C` in it.

## Full-screen programs

For `vim`, `less`, `top` and the like the reply is the screen as it looks now, headed by where the cursor is. Work one step at a time and read the screen after each:

- `less`: `keys: ["PageDown"]` to move, `text: "q"` to leave.
- `vim`: `text: "i"`, then the text, then `keys: ["Esc"]`, then `text: ":wq\n"`. For a plain file edit, `edit_file` is simpler and safer; use `vim` only when the task is about `vim`.
- A program that is stuck: `keys: ["Ctrl-C"]`, then `pty_close` if it does not stop.

## The log: output that scrolled away

You are shown at most about 20 000 bytes a call, the end of what is new. Everything a terminal prints is also kept in a log, so a long build's early errors are not lost:

- The reply of `pty_start`, and any reply that was cut short, ends with a line like `log: /…/terminals/3 (1204 lines so far; …)`. That is a folder of plain-text files, `0001.log` and so on.
- Search it with `grep` on the folder (`grep "error\[" <folder>`), or read one file with `read_file`. They are read-only.
- The log holds finished lines, so it runs up to one screen behind what is on screen now. It does not hold a full-screen program's picture.
- Only the last 12 hours are kept, and everything is deleted when the session ends. A terminal that has exited still has its log until then.
- If a reply says no log is being kept (the disk is full, say), the terminal still works; you only lose the ability to search what scrolled away, so keep commands quiet or redirect their output to a file.

## Habits

- Start a server with `wait_ms` long enough to see it say it is ready, then do other work and look again with an empty `pty_write`.
- Prefer a command that prints less (`cargo build -q`, `--quiet`, `| tail`) over searching a flood afterwards, but when the flood happened, search the log instead of running it again.
- Never type a password or key into a terminal: it goes into the log and the session record.
