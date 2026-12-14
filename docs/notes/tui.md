# The terminal view (`forge tui`)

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

## Not built

- Everything else in the design: the detail pane's model, turn count, context gauge and latest events (the pane
  shows state, cwd and prompt), the attach view, the PTY pane, the chat panel. Enter does nothing yet.
- Refresh is a one-second poll that reads every log in full. A session index or file watching replaces it.
- Verified: unit tests on `TestBackend` (the screen as text), a mutation check on sanitizing, the real `/proc` on
  WSL, and the real binary in a pty (starts, draws, `q` exits 0). Not verified: any other terminal, a long list,
  a narrow window.
