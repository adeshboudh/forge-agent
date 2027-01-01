# Shell mode

Built 2027-01-01. Code: `src/tasks/shell.rs`, `App::shell` and `run_on_terminal` in `src/tui/mod.rs`.

## The problem

Some commands are not the agent's to run: they ask for a password, or need a terminal. `bash` has empty input, so `sudo`
fails or hangs, and a model should not hold administrator rights anyway. The person had to open another window and paste
the output back.

## How others do it

Claude Code has `!` as well: it runs the command and adds command and output to the conversation
(code.claude.com/docs/en/interactive-mode). `git commit` is the model for the terminal half: it starts an editor on the
terminal it has, waits, and goes on.

Rejected: a terminal inside forge's screen. We had one until December 2026, about 4,000 lines (`pty-pane.md`). Lending the
real terminal runs `vim` and `ssh` perfectly with none of that. The price: forge is out of sight while the command runs.

## How it works

1. `!` in an empty box sets a flag on the draft. It is not text, so the sign can change and Backspace can take it back.
2. `needs_terminal` looks at the names of the programs. Most commands need none, and start as a background task.
3. The others get the terminal. `script` (util-linux) sits between: it gives the command a terminal of its own and copies
   what is printed into the log. What the terminal shows is recorded. A password is not shown, so
   it is not recorded, except for letters typed before the prompt has turned the echo off.
4. The end is a `task.end` event with `person: true`. A log has one writer: an idle session's log is written by the
   screen, and a running one's by its worker at the next turn.

The command is not judged. The permission layer stands between the model and the machine, and here no model is involved.

## The sudo rule

The dispatcher refuses it after every other rule, so neither `bypass` nor "always allow" softens it. It reads the
command's text, looking through `bash -c`, `env` and `&&`. **This is not a boundary**: a script that calls `sudo` inside
is not seen. It then fails for lack of a password, unless the system allows `sudo` without one.

## Limits

- NAIVE: programs that need a terminal are known by name. `!!` is the way out.
- NAIVE: a new shell per command, so `cd` and `export` do not last.
- Ctrl+B does not reach forge while a command has the terminal.
- A lent command cannot be stopped from another forge window.
- The output goes to the model provider with the next message. Do not print secrets here.
- macOS uses BSD's `script` and was not tried. Windows lends the console without a record and was not tried either.
