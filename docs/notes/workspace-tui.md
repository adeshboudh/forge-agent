# Single-screen workspace TUI (ticket #6)

Read 2026-12-15/16 from the repo itself (`src/server.rs`, `src/pane.rs`,
`src/tree.rs`, `src/tui/`, `docs/notes/server.md`, `docs/notes/pty-pane.md`,
`docs/notes/emulator.md`), from tmux 3.8 installed locally (probed
`new-session -d`, attach/detach and takeover behavior for `server.md`, not its
source), and from Codex CLI second-hand through the fetch-agent notes already
in `pty-pane.md` (transient deltas, no emulator seen, no human stdin found).
Not read: herdr/zellij/wezterm source, tmux source, Claude Code internals.
Anything claimed about those is not cited.

## The problem

Shells outlive the terminal (server-owned PTYs), and the person and the
model must read the same screen. The old surfaces (line chat, fleet view)
cannot host a shell a person types into. The new client must draw
server-owned shells with colours and a cursor, route almost every key to the
focused shell, and still offer forge commands without stealing keys from
vim. Closing it must change nothing that runs.

## Our choice and the rejected alternative

- **One grid, two readers, as cells.** `Pane::formatted()` walks the same
  `vt100` screen the model reads as text and returns per-cell text plus
  fg/bg/bold/italic/underline/inverse; `ReadFormatted` serves it, `ReadSnapshot`
  is untouched. Rejected: sending `contents_formatted()` ANSI and re-parsing
  it on the client (a second emulator plus an ANSI-to-ratatui layer for the
  same pixels), and diffs (`contents_diff`) as the first version (an
  optimization with its own sync state; full grids are fine over a socket).
- **One keymap table.** `workspace_keys::default_bindings()` is read by both
  `lookup` (dispatch) and `help_entries` (overlay), so they cannot disagree;
  a test pins it. Prefix default Ctrl+Space (what the spec fixed; tmux uses
  Ctrl+B for the same reason: one key the shells rarely need), pressed twice
  sends NUL through. Rejected: modeless function-key commands (they steal
  keys from full-screen programs) and a separate help string (it would rot).
- **Per-key input, ordered by construction.** Every key event becomes one
  `SendInput` roundtrip and the loop awaits each answer, so `ls` cannot
  become `sl`. Rejected: the old watch pane's line mode (a line is not a
  keystroke; vim needs keys) and concurrent fire-and-forget writes (the race
  `pty-pane.md` documents for deny-with-reason).
- **Controlling client by thread + exit.** After `TakeControl` a watcher
  thread parks in `WatchControl`; on takeover the loop quits with "another
  client took over". Rejected: silently fighting over sizes, and retaking
  (two live TUIs would flap the layout).
- **Minimal `[keys]` parser, no new dependency.** One `name = "key"` string
  per action plus `prefix`, quoted dotted names, clear file:line errors.
  Rejected: adding a TOML crate for one section (ticket #12 owns full
  validation) and silently ignoring bad keys (a typo would teach the wrong
  keys).

## What this version does not do

- **NAIVE, labeled in code:** pane borders steal a row/column the PTY does
  not know about (`tree.rs` hands out full totals); a full grid per pane per
  100 ms tick, no diffs; double-width characters overrun a cell; focus
  next/prev cycles tree order but there is no zoom, no scrollback view, no
  mouse (ticket #9), no agents list (#10), no agent pane tools (#7), no chat
  pane (#8); one key per override (defaults can hold several); layout is not
  restored after the server stops; `--resume`/`--model`/`--context-window`
  with no prompt keep the old line chat.
- Old code stays: `forge tui`, the fleet/watch views and the line chat all
  still build and pass; plain `forge` opens them only when stdout is not a
  terminal. Ticket #13 deletes them. (2026-12-16, ticket #13: deleted, see
  `docs/notes/old-tui-parity.md`.)

## Verification

- `cargo test --lib workspace_` 11/11 (keymap round-trips, help==dispatch,
  prefix-twice bytes, Ctrl-C forwards, config override + error lines).
- `cargo test --test workspace_server` 3/3 (colours + cursor travel,
  alt-screen picture with no history, plain snapshot unchanged).
- `cargo test --test workspace_tui_cli` 6/6 real binary in a PTY (opens on
  the folder's space, typing echoes, tab/split/focus, prefix-twice through a
  custom prefix, override replaces a default, `?1049l` restore on quit).
- `cargo test` full: 530 passed, 0 failed. `cargo clippy --all-targets --
  -D warnings` clean. `cargo fmt --check` clean.
- Chat/connect fallout of the routing change: `chat_cli` + 5 `connect_cli`
  tests now drive the kept line chat with stdout redirected to a file
  (`support/tty.rs::Chat`), stdin still a terminal; all pass.
