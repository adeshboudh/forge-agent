# Mouse: click, drag, wheel, selection and forwarding (ticket #9)

Read 2026-12-16 from the crate sources on this machine (`crossterm` 0.29
`src/event.rs`: `EnableMouseCapture` writes
`?1000h ?1002h ?1003h ?1015h ?1006h`, so a real terminal sends SGR and the
tests send SGR too; `vt100` 0.18.1 `src/screen.rs`: `MouseProtocolMode`
(None/Press/PressRelease/ButtonMotion/AnyMotion) set by `?9 ?1000 ?1002
?1003`, `MouseProtocolEncoding` (Default/Utf8/Sgr) set by `?1005 ?1006`,
plus `contents_between` for selections and `set_scrollback` for the scrolled
view) and from the repo itself (`server.rs`, `pane.rs`, `tree.rs`,
`workspace_tui.rs`, `workspace_keys.rs`). tmux 3.8 probed by behavior, not
read; herdr/zellij/wezterm/Claude Code internals not read and not cited.

## The problem

The TUI is a client; the server owns the panes. A mouse event arrives as a
screen coordinate, but acting on it needs a pane/tab/space/split id, and a
program that asked for mouse events (vim, htop, less) needs the event
re-encoded in the flavour it asked for. The scrolled rows must come from the
server (it owns the emulator), while the scroll position stays client-side.
Selection copy must cross from the emulator to the clipboard.

## What other systems do

- **crossterm** (read): one `EnableMouseCapture` enables all tracking modes
  and asks for SGR; parsing accepts X10/UTF-8/SGR regardless. The TUI copies
  this: capture on start, disable on exit, panic hook chained after
  `ratatui::init`'s so reporting turns off on panic too.
- **vt100** (read): the mode/encoding a program asked for is queryable, and
  the scroll position is shared mutable state served move/copy/move-back
  under one lock (`Pane::snapshot` already does this; `formatted_at` reuses
  the shape). Selection text comes from the formatted cells client-side,
  which the crate's `contents_between` would do server-side; either is
  equivalent for un-wrapped text.
- **tmux** (probed behavior, not source): mouse reaches pane programs when
  they ask, otherwise it selects and scrolls. Same precedence copied here.

## Our choice and the rejected alternative

Pure module `src/mouse.rs` (hit-testing, SGR/X10/UTF-8 encoding, base64 and
OSC 52 by hand, selection text) with unit tests; the server only adds two
requests (`ReadPaneView`, `PaneMouse`) and the TUI only hooks them in.
Forwarding wins over focus/scroll per event; the wheel scrolls a
client-side offset that new output snaps back to live; selection copies
through OSC 52; Shift is ignored so terminals that bypass capture on Shift
keep native selection; `mouse_capture = false` disables capture while
prefix-PageUp/PageDown keep scrolling on the keyboard.

Rejected: teaching the server screen coordinates (it must stay
client-agnostic) and sending scrolled diffs instead of full screens (an
optimisation with its own sync state; full grids are fine over this
socket).

## What this version does not do

- **NAIVE, labeled in code:** selection joins wrapped rows with newlines
  (the client cannot see the wrap flag); horizontal wheel (66/67) is
  best-effort; one scroll step is 3 rows, two notches per keypress.
- tmux and some terminals swallow OSC 52, so selection copy may silently do
  nothing there; a hard kill (`kill -9`) leaves reporting on until `reset`.
- No link clicking, no zoom, no agents-list clicks (ticket #10 owns that
  pane when it exists).
