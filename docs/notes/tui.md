# The terminal view (`forge tui`)

> 2026-12-16, ticket #13: superseded — `forge tui`, the fleet view and the
> watch pane are deleted. Plain `forge` opens the single-screen workspace;
> parity with the new screen is mapped in `docs/notes/old-tui-parity.md`.

First slice: the fleet view. Design sample: the Fleet artboard at
https://claude.ai/artifact/UZ8NQGt3d6ArqfUhHo7Wcc. I have not read how Codex CLI or pi structure their TUIs, so I
make no claim about them; ratatui's model is from its documentation.

## Decisions

- **Immediate mode.** `draw` rebuilds every widget from `View` each frame and ratatui diffs against the last frame.
  Nothing on screen is an object to update. State changes, then we draw again.
- **A reader, not a controller.** `forge tui` starts nothing and owns no session. It re-reads the logs every second
  (`session::list`), as `forge ps` does, so the view and `ps` cannot disagree. Closing it changes no run.
- **Selection is an id, not a row number.** The list sorts by last write, so a busy session moves up between
  refreshes; a row number would silently select a different session. A test pins this.
- **A blocking loop, not async.** The only work is reading files and waiting for a key, and `event::poll(timeout)`
  already waits with a deadline.
- **Raw mode swallows Ctrl-C.** The terminal stops sending SIGINT, so Ctrl-C arrives as a key event and `on_key`
  handles it. `ratatui::init` also installs a panic hook that restores the terminal.
- **Model text is sanitized.** A prompt is model- or user-written text and it goes to a screen that interprets escape
  sequences. The cells go through `render::one_line`, the same filter `forge ps` uses. The test fails if that is removed.

## CPU and RAM in the status bar

Machine-wide figures from `/proc/stat` and `/proc/meminfo`, parsed by hand (`src/tui/metrics.rs`).

- CPU is the change between two readings of cumulative counters, so the first frame shows `--`, not `0%`.
  iowait counts as idle. `guest` time is already inside `user`.
- RAM in use is `MemTotal - MemAvailable`, not minus `MemFree`: Linux spends free memory on caches it gives back, so
  free is always near zero.
- **Rejected: `sysinfo`.** It would cover macOS, but 0.40 needs rustc 1.95 and this project declares 1.91, and it is a
  platform matrix for two numbers. The cost: **Linux only**. Elsewhere the bar shows `--`.
- Machine-wide, not forge's own process: the load of an agent session is the programs it starts, not forge.

## Watching a session (Enter on a row)

The same events `forge attach` shows, in a pane, with the approval as a dialog. Design: the Attach artboard.

- **`Watch` is a model; the loop does the I/O.** `on_key` returns an `Action` (answer, cancel, back) and `App` carries it
  out over the control socket. So the pane is tested with plain events and no sockets, and the glue has its own tests
  against a real socket (`tui::tests`) and the real binary in a pty (`tests/tui_cli.rs`).
- **Only what is in the log.** Streaming deltas are not durable events, so this pane shows whole messages, as
  `forge attach` does. Live token streaming would need the viewer to be the process that runs the model.
- **A question is state, not an action.** `attach` keeps a set of answered ids because it asks the moment it sees a
  question. Here the dialog just shows what is open and a later `approval.decision` closes it, so a replayed old
  question leaves nothing open. I first wrote the set here too; a mutation check showed nothing used it, and it was removed.
  A decision by someone else (another viewer, `forge cancel`) closes the dialog the same way.
- **You cannot approve what you cannot read.** The dialog is a fixed size. A request whose arguments do not fit it,
  or a terminal too small for it, can only be denied, and the dialog says where to read it (`forge attach <id>`). The
  CLI prints arguments in full for the same reason. Deny is the default and is always available.
- **Leaving never stops the session; F4 does.** `q`, Esc and Ctrl-C go back to the list and the session keeps waiting.
  Cancelling is a different, deliberate key. Function keys, because the planned PTY pane will pass every other key to
  the program inside it.
- **Sending is async, the loop is not.** `control::send` is async. The view runs on a `spawn_blocking` thread and
  calls `Handle::block_on`, with a two-second timeout so a session that does not answer cannot freeze the screen. Calling
  `block_on` on the runtime's own thread would deadlock. A bug found on the way: `tokio::time::timeout` must be created
  *inside* the async block; created outside, it needs a runtime to exist already and panics in a test.
- **A send that fails keeps the question open** and says why in the header, so the session is never left waiting with
  no dialog.

### Found along the way

- `render::preview`, the CLI's approval text, escaped argument *values* but not argument *names*. Names are model text
  too. Fixed, with a test that fails on the old code. (The TUI filters them separately.)
- `render::show` printed straight to stderr, so it could not feed a pane. It is now `describe`, which returns the text, and
  `show` prints it; the CLI output is unchanged.

## The detail pane (model, turn, context, latest)

- **The window had to be written down.** `--context-window` is a CLI flag, so no log said how big a session's window
  was, and a percentage needs one. `run.start` now carries `context_window` (optional, serde default), so old logs
  still read, and a session run without compaction shows a token count and no bar.
- **One measurement, one definition.** The gauge shows the size of the last prompt the provider reported. Which
  `usage` still counts (not one older than a prune or checkpoint) is decided by `compaction::measured_tokens`, which
  `is_full` now uses too, so the gauge and the compactor cannot disagree. After a prune it shows `-`, not a stale figure.
  The `|` is `CompactionConfig::threshold`, the runtime's own 75%.
- It lags the true size by about a turn, for the reason `is_full` documents: the figure does not include the newest
  tool results.
- **Latest** is the last events as `forge attach` words them (`render::describe`), taken from `Summary::recent`, the
  newest five events of each log.

## Scrolling the transcript

- Up/Down move one row, PgUp/PgDn half a screen of rows, Home the oldest, End back to following. Navigation keys
  only, because the planned PTY pane will pass letters to the program.
- **The offset counts rows from the end, not screen lines.** A row has an identity; a line number depends on the wrap
  width. While scrolled back, each new row bumps the offset by one, so the text you are reading stays put (a test fails
  without it). The title says how many rows are below.
- NAIVE: a row taller than the pane cannot be scrolled inside; only its last lines show. Line-level scrolling needs the
  wrap width at key time.

## Not built

- The PTY pane. The Attach and PTY artboards show it. (Typing a message into a running session is built; see
  `steering.md`.)
- Wrapping counts characters, not display width, so a double-width character (CJK, emoji) overruns its row by a cell.
- Refresh is a one-second poll that reads every log in full. A session index or file watching replaces it.
- Verified: unit tests on `TestBackend` (the screen as text); mutation checks on both the sanitizing and the "cannot
  approve what does not fit" rule; the real `/proc` on WSL; the real binary in a pty answering a real socket, repeated
  15 times. Not verified: any other terminal, a narrow window, a long list, a live model.
- The pty test cannot read the screen as text, only the bytes ratatui wrote, and its frame diff skips unchanged
  cells, so a phrase with a space can arrive in pieces. Its needles are single words.
