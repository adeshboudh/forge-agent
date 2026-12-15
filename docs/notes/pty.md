# Interactive commands: how Codex CLI does it, and what we do

> 2026-12-16, ticket #13: superseded — `tools::pty` (`pty_start`/`pty_write`/
> `pty_close`) is deleted. Server-hosted panes and the pane tools replace it.

Read on 2026-12-14 through a fetch agent, from `openai/codex` `main`. Anything marked **unconfirmed** was not seen in
source. Our decisions are at the end.

## The problem

`bash` runs a command once, on pipes, with no terminal. Three things go wrong for interactive work:
programs that check `isatty` behave differently (no prompt, no colours, no progress), anything that asks a
question hangs until the timeout, and the model cannot answer a program that is still running.

## Codex CLI ("unified exec", `codex-rs/core/src/unified_exec/`, `utils/pty`)

- **Two model-facing tools.** `exec_command(cmd, tty, yield_time_ms, max_output_tokens, …)` and
  `write_stdin(session_id, chars, yield_time_ms, max_output_tokens)`. `tty` defaults to false.
- **Result.** A text block: chunk id, wall time, `Process exited with code N` or
  `Process running with session ID N`, original token count, then the output. A command that exits during
  the first call is never stored.
- **Waiting.** `exec_command` yields after 10 s by default (250 ms to 30 s); a non-empty `write_stdin` after
  250 ms; an empty `write_stdin` polls for 5 s to 300 s. A process still running at the deadline is not killed.
- **Output.** A 1 MiB head and tail buffer drops the middle; each response is capped to 10 000 tokens by default.
- **Terminals.** Ids are random integers. Up to 64 live; at the cap the least recently used exited process goes
  first. Dropping a process terminates it. **Unconfirmed:** where session shutdown calls this.
- **No escape-sequence parsing that I saw.** Instead the child's environment is set to `TERM=dumb`, `NO_COLOR=1`,
  `COLORTERM=""`, `PAGER`/`GIT_PAGER`/`GH_PAGER=cat`, `LANG`/`LC_ALL=C.UTF-8`, so programs do not emit them.
  **Unconfirmed:** whether the output type strips anything (`output.rs` was not read).
- **Spawning.** On Unix it calls `openpty` itself, then `setsid()` and `TIOCSCTTY` in the child, so the child leads
  its own session and process group. `portable-pty` is used elsewhere (Windows has its own ConPTY code).
- **Killing.** `killpg(pgid, SIGKILL)`, so grandchildren die too. Ctrl-C is the byte `\x03` written to the PTY.
- Window size is 24 x 80. Writing to stdin has its own approval check with an 8000 byte limit (**unconfirmed**
  how it works).

## What we do, and where we differ

- **Same shape, three tools:** `pty_start`, `pty_write`, `pty_close`. A command that exits in its first call is
  not kept. `pty_write` with empty text polls.
- **Settle, not only a deadline.** A call returns when the process exits, or when output has arrived and then
  gone quiet for 150 ms, or at the deadline (default 2 s, at most 30 s). Codex waits for its deadline unless the
  process exits; a prompt that has appeared would still cost a full wait there. Our rule means a REPL's prompt
  returns at once.
- **`portable-pty`** for spawning, as the architecture names it, instead of raw `openpty`. It also gives the child
  its own session; we kill by process group like Codex.
- **Environment:** credentials stripped exactly as for `bash` (one shared function), plus Codex's terminal
  variables so output is plain.
- **NAIVE, labelled in the code:** escape sequences are stripped by a small state machine and a lone carriage
  return becomes a newline, so a progress bar prints one line per redraw. A terminal emulator crate such as
  `vt100` would give the real screen. At most 8 live terminals, with no pruning. Terminals do not survive a
  resume: the process owns them.
- **Permissions:** `pty_start` and `pty_write` are external effects, so in work mode **every write asks**. That is
  safe and tedious. Approving a program but not each keystroke needs the OS sandbox (checkpoint 5).
