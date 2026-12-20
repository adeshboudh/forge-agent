> **Removed (December 2026).** The PTY tools (`pty_start`, `pty_write`, `pty_close`), the terminal strip in `forge tui`, the
> control requests that listed, read and typed into terminals, the terminal logs, the built-in `terminals` skill and the
> `vt100` dependency are all deleted. Why: nothing the agent needed required a person to type into the model's terminal,
> and the multiplexer was about 4,000 lines (a screen emulator, a key-name table, a log writer, a poll loop in the TUI) for
> that. Interactive programs now have no tool at all: the model has `bash` (one command, run to the end). `portable-pty`
> stays as a dev-dependency only, because `tests/support/tty.rs` runs the real `forge tui` in a pseudo-terminal. This note
> is kept as a record of what was weighed. The next step if interactive programs matter again is to start from what it
> says about Codex and opencode, not from the deleted code (it is in git history before the removal commit).

# Showing a session's terminals in `forge tui`

The model can start terminals (`pty_start`, `pty_write`, `pty_close`; see `pty.md`). Today a person sees only what the
model chose to say about them. The design sample (AttachPty artboard) shows a live terminal beside the transcript.
This note is what a real system does, what our own code makes easy or hard, and what I would build. I corrected my
own first lean here: I said "put snapshots in the log"; reading the sources showed that is the wrong call.

## What Codex CLI does (read 2026-12-14 through a fetch agent; `codex-rs/{core,tui,rollout}`)

Verbatim file text except where marked SUMMARY. `chatwidget.rs` came back truncated (about 39k of 97k characters).

- **No terminal emulator seen.** PTY bytes are split into UTF-8-safe chunks and appended as plain lines
  (`on_exec_command_output_delta` -> `append_output`). I did not grep the whole repo, so this is "not seen".
- **A short tail, not a screen.** `UnifiedExecProcessSummary` keeps `MAX_RECENT_CHUNKS = 3` plus a pending line. A
  footer lists running background terminals by command; `/ps` lists them with `recent_lines()` (SUMMARY); `/stop`
  kills all of them.
- **Live output is transient.** `rollout/src/policy.rs` lists `ExecCommandOutputDelta`, `TerminalInteraction`,
  `ExecCommandBegin` and `ExecCommandEnd` as "Transient, non-durable events". The only durable copy is the model's own
  function-call output (and a 64 KiB middle-truncated aggregate in one history mode).
- **Bounded live stream.** 8192 bytes per delta event, at most 10 000 delta events per call (past that, dropped), slow
  consumers lose chunks (`Lagged` ignored). 1 MiB retained transcript, 64 processes.
- **No human stdin found.** `write_stdin` comes from the model's tool call; `TerminalInteraction` only *displays* what
  the model wrote. The person can interrupt, `/ps` and `/stop`. Inferred from what was read, not proven.
- Not read: `exec_cell`, the bottom pane, `process_manager.rs`, the app-server protocol.

## What our own code says

- **Our events already follow Codex's rule.** `EventPayload::is_durable` excludes `AssistantDelta` and `ToolOutput`:
  a durable event is something that *happened*; a delta is a view of something that happened, and the assembled
  message carries it. Screen snapshots in the log (my first lean) would break that and cost volume for no replay value.
  So live terminal output is **not** an event.
- **Our terminals do not draw.** They run with `TERM=dumb`, `NO_COLOR=1`, pagers off (`TERMINAL_ENV`), so the bytes are
  plain text with at most stray CR/LF. A `vt100` screen emulator would add a dependency to render text we already have.
  It becomes worth it only if terminals ever run with a real `TERM` so full-screen programs work, which is a
  different feature (and the model could not read such a screen anyway).
- **The model drains the buffer.** `Output.pending` is taken by the model's `collect`. A viewer reading the same field
  would steal output from the model or see nothing. A viewer needs its own bounded history with absolute offsets
  (bytes ever written), so any number of viewers can read "from offset N" without consuming.
- **The control socket is one-way.** A client sends a line and hangs up (`send`). Reading terminal output needs a
  reply, so it needs a request/response op.
- **The terminals live in the tool layer** (`tools::pty::Ptys`) and the socket in `session::control`. The socket must
  not depend on the tools, so the session process hands the control server a small trait object (list, read-from-offset,
  write), defined on the session side and implemented by `Ptys`.

## Where the real designs split

1. *Where the human's view comes from:* Codex pushes transient events to a TUI that is **the same process as the
   agent**; our viewer is a **different process**, so it has to ask. Polling by offset (like `Follower` on the log)
   or a held-open subscription.
2. *Whether the human can type:* Codex appears not to allow it. The AttachPty sample does.

## What I would build

**Step 1, watching (read only).** The watch pane gets a terminals strip: each live terminal with its last lines, and a
key to open one full-height. Live only, from the session process, polled every 100 ms by offset.
- Control socket: `Request::Terminals` and `Request::ReadTerminal { id, from }`, each answered with one JSON line.
  First reply-bearing ops; `send` stays for one-way ones.
- Rejected: a held-open subscription. More moving parts (backpressure, a client that stops reading) for the same
  picture at 10 frames a second. Cost of polling: up to 100 ms stale, and a request per terminal per poll.
- Rejected: `vt100`, per above. Rejected: log snapshots, per above.
- A history cap per terminal (a fixed ring, as the model's own buffer has), so a chatty program cannot grow memory.
- Text from a program is untrusted on a screen that interprets escapes: it goes through `one_line`, like model text.

**Step 2, typing (separate decision, below).** `Request::Type { id, text }` writes to the terminal.

## The decision step 2 needs

Every model `pty_write` asks for approval in work mode, because typing into a program is as powerful as `bash`. A
person typing is the authority, so it should not ask. But the model and the person would then write into the same
program with nothing ordering them, and typed text could answer a prompt the model was about to answer. Options:
let it interleave (simple, and a person who types knows they are doing it); or refuse human input while the model has a
`pty_write` pending. I would take the first and say so in the pane.

## What breaks next

- Terminals do not survive a resume (the process owns them), so the strip is empty after one.
- A session that is not a `--detach` worker has no socket, so no strip.
- Polling reads cost a socket round trip per terminal per tick; a session with 8 busy terminals is 80 a second.

## As built (step 1, watching)

- `session::terminals`: `TerminalInfo`, `TerminalRead` and a `Terminals` trait. `tools::pty::Ptys` implements it, and
  `main` hands it to the control server (`offer_terminals`), so `session` never depends on the tools.
- **A second buffer, not the model's.** `Output` keeps `history` (the last 64 KiB, with the count of bytes before it)
  beside `pending`, which the model's `collect` still drains. A test reads a terminal twice as a viewer and then polls
  as the model, and the model still gets the line.
- **Offsets, not "since last read".** A viewer asks from the byte offset it stopped at, so any number of viewers read
  the same output, and a viewer that fell behind is told `lost` instead of silently skipping. A read never ends in the
  middle of a UTF-8 character: it waits for the rest.
- **The socket answers for the first time.** `Request::Terminals` and `ReadTerminal { id, from }` get a `Reply` line
  back; `control::ask` is the client. Everything else stays one-way. A session with no terminals to offer answers with
  an empty list, not an error.
- **The pane:** a strip of 8 rows under the events for the selected terminal, Tab to cycle, F2 to give it the whole
  pane. It polls every 250 ms with a 500 ms timeout; any failure leaves the screen as it is (a session that has just
  ended still shows its last output) and backs off 2 s. Output goes through `one_line`, like model text.
- Verified: unit tests on both sides, real PTYs against the trait, the real binary in a pty (10 of 10) reading a
  terminal over a real socket. A mutation that never advances the read offset fails two tests.

### Not built / known limits

- **NAIVE:** escape sequences are stripped when read, from whatever slice the viewer asks for, so a sequence cut
  exactly at a read boundary leaks a few characters. Terminals run with `TERM=dumb`, so this is rare.
- The pane keeps 16 KiB per terminal; the session keeps 64 KiB. A viewer that opens late sees the last 64 KiB.
- Selection is an index, so if an earlier terminal closes the selection moves to the next one.
- Polling: 1 + N requests per tick for N terminals.
- Step 2 (typing into a terminal) is not built, and neither is `forge attach` showing terminals.

## As built (step 2, typing)

Decided with the user's default: **interleave**. A person's typing needs no approval (they are the authority) and lands
between the model's writes. Rejected: refusing human input while the model has a `pty_write` pending. It is simple, but it
gives the model a veto over the keyboard, and a model waiting on its own approval would block the person. Switching
is one condition in `Ptys::type_into`.

- `Terminals::write` (default: refuse, so a watch-only implementor still works) and `Request::Type { id, text }` with
  `Reply::Typed { error }`. It is the third request that answers, and it answers *after* the write, so a client that
  waits keeps its lines in order. The handler calls the blocking write through `spawn_blocking`, as the model's
  `pty_write` does, because a program that is not reading can hold a write.
- **Shared writer, one lock.** The person and the model write through the same `Mutex`, so each write lands whole. A
  test types from both at once, 15 lines each, and checks no line mixes the two. Making the person's write release the
  lock between two halves fails that test in 5 of 5 runs.
- **The pane:** F3 starts typing to the selected terminal. While it is on, **no letter is a command** (`y`, `n`, `q`, `i`
  are text, so typing "yes" cannot approve a question). Enter sends the line and its newline (an empty line sends just a
  newline), Ctrl-C and Ctrl-D go to the program, Esc leaves, Tab changes the target and drops the line. The box says
  which terminal it is, and that the model may type too. Scrolling, F2 zoom and F4 cancel still work.
- **The target is an id, not a position.** If that terminal closes mid-line, the typing ends and the line is dropped,
  so the rest cannot go to whichever terminal became selected.
- A write that fails (no such terminal, the program has exited, more than 8000 bytes, a watch-only session) keeps the line
  and says why in the header.
- Verified: real PTYs against the trait; the socket's ordering and error replies; the pane model and its safety rule
  (a mutation that lets letters through fails four tests); the real binary in a pty typing a line (10 of 10).

### Not built / known limits (step 2)

- **NAIVE, line mode.** One request per line. Sending each key would use one connection per key, and the server handles
  connections in separate tasks, so keys could arrive out of order (`ls` as `sl`). A persistent ordered stream would fix
  it. Full-screen programs do not work in these terminals anyway (`TERM=dumb`).
- **Nothing in the log records that a person typed.** The control socket cannot write the log (one writer), and putting
  the keystrokes in it would store passwords. The terminal's own echo shows the typing to the model through its reads
  (unless the program does not echo, as for a password). A content-free "a person typed N bytes" event would need a path
  from the socket to the loop, like the inbox.
- The typed line is not shown in the terminal strip until the program echoes it back.
- `forge attach` cannot show or type to terminals.

### A race this step exposed (and fixed)

Deny-with-reason sends `Say{reason}` and then `Approve{allow:false}`, each on its own connection, and the server handles
each connection in its own task. Both were fire-and-forget, so nothing guaranteed the reason was queued before the
denial let the loop move on. The test for it failed once in a full run (it had passed the run before). The fix is the same
one `Type` uses: `Say` now answers (`Reply::Said`) once it is queued, and the TUI waits for that before sending the
denial. 25 of 25 repeats of that test pass. The lesson is general: two requests on two connections have no order unless
the client waits for the first answer.
