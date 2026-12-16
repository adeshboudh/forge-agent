# Interactive commands: how Codex CLI does it, and what we do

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
- **Environment:** credentials stripped exactly as for `bash` (one shared function), plus Codex's pager and colour
  variables so output is plain. `TERM` differs from Codex: see the last section.
- **NAIVE, labelled in the code:** at most 8 live terminals, with no pruning. Terminals do not survive a
  resume: the process owns them. (Escape sequences used to be stripped by a byte state machine; see the next
  section.)
- **Permissions:** `pty_start` and `pty_write` are external effects, so in work mode **every write asks**. That is
  safe and tedious. Approving a program but not each keystroke needs the OS sandbox (checkpoint 5).

## A terminal emulator for what the model reads (2026-12)

Read from `vt100` 0.18.1's source and tried in a scratch crate before use. Rust 1.85, so under our 1.91; it adds
`vte`, `unicode-width` and `itoa`.

**The problem.** A program writes commands, not text. Stripped as bytes, a progress bar is a hundred lines and a
full-screen program (`vim`, `less`) is nothing readable. **How others do it.** Codex avoids the problem: `TERM=dumb`
and no parsing (above). The architecture note we were given (a multiplexer) wants the emulator and two projections,
clean text and a grid snapshot. (tmux-based agent harnesses read `capture-pane`; that is from memory, not read.)

**Our choice.** `src/tools/screen.rs` wraps `vt100` with *scrollback 0*. Then `on_scroll` fires for every row that
leaves the top of the screen, which is a lossless, ordered stream of finished lines; the 24 x 80 screen is the part
that can still change. A look returns finished lines plus the screen, minus the lines the model has already seen
(the common prefix with what it was shown last time). A full-screen program (alternate screen) is returned as a
snapshot with the cursor instead, since there is no "since last time". **Rejected:** `vt100`'s own scrollback and
stepping `set_scrollback`; its length is capped, so "how many lines are new" is unknowable once it fills, and
`on_scroll` has no such limit. **Rejected for now:** keeping the stripper beside it; two views of one stream
disagree.

**Checked, not assumed:** a progress bar collapses to its last state; a 200-column line is one line, on screen and
after it scrolled off; a prompt that gets an answer shows the echo and the answer; 200 000 lines of `seq` keep the
end and say what was dropped; a half-received UTF-8 character is not broken.

**What breaks next.** Colours and styles are dropped, so a highlighted menu entry is invisible. The `forge tui`
terminal strip still shows stripped bytes. A wrapped line that scrolls off exactly at a look may be split.

## Real full-screen programs: `TERM`, answers and keys (2026-12)

Decided in a grilling session before the code; the reasons are in the commit.

- **`TERM=xterm-256color`.** `NO_COLOR` and the pagers stay off. Checked against real `less` and `vim` on Linux: `less`
  shows lines 1 to 23 with its `:` prompt and the cursor at row 24; `vim` shows its empty buffer, the status line and the
  cursor, edits a file and saves it.
- **The terminal answers two questions.** `vt100` leaves a program's "where is the cursor" (`ESC[6n`) and "what are you"
  (`ESC[c`) to the caller (`unhandled_csi`). We answer those two and nothing else; an unanswered optional query costs a
  program a short wait. The answers go through the same locked writer as typing, so one never lands inside a typed
  line, from their own thread so a program that stops reading input cannot stall the reader. They are protocol, not
  input, so nothing logs them.
- **`pty_write` takes `keys`.** Escape, arrows and Ctrl-C are not characters, and models write names far more reliably
  than raw control bytes. A closed list (Enter, Tab, Esc, Backspace, Delete, arrows, Home, End, PageUp, PageDown,
  F1 to F12, Ctrl-letter); anything else is an error before anything is typed or approved. Arrow keys follow the mode the
  program switched on (`ESC O A` or `ESC [ A`), read from the emulator.
- **Not done:** only the Linux pseudo-terminal was exercised; ConPTY on Windows was not. The 24 x 80 size is fixed.
  Terminals the person watches in `forge tui` still show stripped bytes.

## The terminal log (2026-12)

The model sees at most 20 000 bytes a call, so the start of a long build was lost. Each terminal now writes its
finished lines to `<session>/artifacts/terminals/<id>/NNNN.log`; the reply names the folder (on the first call, and
whenever it cut the output) and `grep` or `read_file` search it. Decided in a grilling session; the reasons and the
rejected options are in `docs/adr/0002`.

- **Reuse, found by reading the code.** The plan was a new read-only exception in `security/paths.rs`. It already
  existed: bash saves long output under `artifacts/` and `resolve_for_read` lets `grep` and `read_file` read it. The
  change is one condition (a folder inside it may be named).
- **Whole lines, no raw bytes.** The emulator hands each finished row over a second time (its own copy, so the log
  does not depend on when the model looks). Plain text, wrapped lines joined, no colour. A full-screen program's screen
  is not logged. At the end of a terminal's life the screen it left is added.
- **Segments.** 25 MiB or an hour, deleted at 12 hours since their newest line, 50 MiB total. The clock is passed in, so
  the tests move it forward 13 hours instead of waiting. No timer: it sweeps when a segment closes and when the model
  looks.
- **Checked on Linux with real terminals:** `seq 1 200000` is cut to its end for the model, and `grep '^123456$'` over
  the log folder finds the line the model never saw; a finished command's log is still searchable; the logs are gone
  when the session ends; a crashed run's leftovers are cleared; an unwritable log is reported once and the terminal
  carries on. Each of four mutations (stop writing, forbid folders, skip the clean-up, skip the end-of-session
  removal) fails the test meant to catch it.
- **Not done:** the person watching in `forge tui` is not yet told when a log stops (the next piece). On Windows the
  logs are written and cleaned the same way, but only the unit tests ran there, not a real terminal.

## The viewer reads the same screen (2026-12)

`forge tui`'s terminal strip used to be fed raw bytes by offset, stripped of escapes by a `clean()` function: a 64 KiB
byte ring in the session, `next`/`lost` in every reply, and a viewer that had to be told when it had missed some. All of
that existed to let a second process re-read a byte stream, and none of it could draw a program that moves the cursor.

Now `ReadTerminal { id }` answers with the emulator's screen (`TerminalRead { screen, running, exit, log_trouble }`) and
the viewer replaces what it drew. A snapshot has no position to lose, so the ring, the offsets, `lost`, `clean()` and
`complete_prefix` are gone, and a viewer that stops for a minute has nothing to catch up on. The strip shows the newest
rows of the screen; zoom shows the whole screen (24 rows). It does not scroll back: what has scrolled off is in the
terminal's log, which is for searching, and a pager in the pane would be a different feature.

- **Rejected: a second emulator in the viewer process, fed raw bytes.** It would draw identically, but it needs the byte
  ring back, needs the viewer to know when it missed bytes (its screen would then be wrong, silently), and ships raw
  program output over the socket. The snapshot is about 2 KB a poll at 100 ms.
- **The disk-full notice.** `log_trouble` is `None` while the log works. When it could not be made or stopped being
  written, the strip's last row says `no log is being kept: <reason>` (amber; the title is too narrow to hold a reason) for as long as that is true. The model hears it once, in its own
  reply; the person sees it all the while, because they are not reading replies. `#[serde(default)]`, so an older
  session that does not send it reads as "fine".
- **A wire change.** `ReadTerminal` lost its `from`, so a `forge tui` and a session from different versions will not
  agree on terminals until both are updated (the rest of the viewer keeps working: a failed read just backs off).
- **Checked on Linux with real terminals:** `seq 1 200` shows at most 24 rows and the start has scrolled off; a program
  that clears the screen and draws at row 5, column 10 shows as that picture; a log that cannot be made, and one whose
  folder is deleted mid-run, both reach the viewer as `log_trouble`; blanking `view()` fails five tests, and reporting no
  trouble fails the two log ones.
- **Still not done:** a person cannot press keys into a full-screen program from the pane (the pane types a line at a
  time); the model can, through `pty_write`'s `keys`.

## The built-in `terminals` skill (2026-12)

The terminal tools now take named keys, show full-screen programs as a screen, and keep a log, which is too much for
a one-line tool description. `load_skill "terminals"` returns a page on when to use a terminal rather than bash, the
three calls, the key names, driving `less` and `vim` one screen at a time, searching the log, and what the "no log"
message means. The tool descriptions keep their short rules, and `pty_start` ends with one sentence pointing at the skill.

- **Compiled in, not an install-directory file.** `include_str!("skills/terminals.md")`, so it exists on any machine the
  binary is copied to and cannot be a different version from the tools it describes. Codex and Gemini CLI ship their
  defaults as files; I did not read how they find them, so I cannot say what they do about a copied binary. This is a
  choice for a single-binary tool, not a finding.
- **A third, lowest tier.** `skills::with_builtin(found)` adds what is missing and sorts by name (the manifest is part of
  the cached prefix). A project or user skill of the same name replaces it, so a team can write its own rules. `discover`
  is unchanged, so what a folder holds is still testable on its own.
- **Always registered.** With a built-in there is always at least one skill, so `load_skill` is always a tool and the
  pointer in the `pty_start` description never leads nowhere.
- **Said to be built in.** The line before the text reads "built into forge" instead of "from a file", because it is not
  one. Same rule as any skill: it cannot change permissions.
- **A guard against drift.** A skill is prose, so nothing would notice if it said to press a key that no longer exists.
  A unit test reads the key list out of the skill and asks the encoder to accept every name, and checks that
  it matches the list the encoder reports. Renaming `Esc` to `Escape` in the skill fails it.
- **Not checked:** whether a model reads the skill and uses it well. That needs a real model on real tasks, which I did
  not run; the tests show the skill is found, loads, and agrees with the tools.
