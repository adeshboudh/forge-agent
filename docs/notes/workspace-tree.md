# Space/tab/pane tree and layout (ticket #5)

Read 2026-12-15 from the repo itself (`src/server.rs`, `src/pane.rs`,
`docs/notes/server.md`, `docs/notes/emulator.md`, `docs/adr/0001-one-server-hosts-everything.md`)
and from the tools on this machine: `herdr --help` plus `herdr workspace/tab/pane/split/resize/layout --help`,
and `tmux list-commands` filtered to `split-window`, `resize-pane`, `select-pane`,
`new-window`, `kill-pane` (tmux 3.8). I did not read tmux's or herdr's source,
nor any Codex/Zellij internals; claims about their internals below are general
knowledge, not citations.

## The problem

Ticket #3 left a space as a flat bag of panes: no tabs, no splits, no focus,
no sizes, no overlap warning, no controlling client. The TUI (ticket #6) cannot
draw borders or route keys without a layout, and two terminals cannot share one
server without agreeing who sets sizes. The layout rules (ratios, minimums,
what closing the last pane means) must be testable without spawning a PTY.

## What other systems do

- **Our own server** (read): one JSON request per line, one reply per line,
  `op`/`reply` tags, `Client` library shared by tests and CLI. Ticket #5 keeps
  that framing exactly, which forces the detach "push" to be a held-open reply
  rather than an unsolicited message (see below).
- **herdr** (help text read): `workspace create/get/focus/close`, `tab create/get/focus/close`,
  `pane split --direction right|down --ratio`, `pane resize --direction left|right|up|down --amount`,
  `pane layout`, `pane focus`. So splits are directional with a ratio, resizes are
  relative nudges, and layout is a queryable object. New splits take focus.
- **tmux** (command list read): `split-window -h|-v -p percentage`, `resize-pane -L|-R|-U|-D`,
  `select-pane`, `new-window`, `kill-pane`. Same shape as herdr: directional splits
  with a percentage, relative resizes, killing the last pane kills the window.
  Where we differ on purpose: tmux sizes follow the attached client implicitly;
  our server stores an explicit terminal size per space set by the controlling
  client, because headless tests and a future remote client have no terminal of
  their own to measure.

## Our choice and the rejected alternative

Pure module `src/tree.rs` (space → tabs → binary split tree, ratios, minima,
focus order) with no I/O; the server holds `Space { panes, layout, terminal,
sessions }` and `src/server.rs` only wires protocol to tree calls. This keeps
the parallel ticket #4 merge mechanical: real logic lives in the new file.

- **Splits carry stable ids; resize sets an absolute ratio.** Rejected: herdr/tmux-style
  relative nudges (`resize --direction left --amount`). Absolute ratios make the
  layout a pure function of (tree, total), so a test asserts exact rectangles and
  the client draws exactly what the server computed. A TUI drag converts to a ratio
  before sending.
- **`Vertical` splits columns (side by side, tmux `-h`, herdr `right`);
  `Horizontal` splits rows (stacked, tmux `-v`, herdr `down`).** Ratios are the
  first child's share, clamped to 0.1–0.9; layout clamps each side to
  `MIN_ROWS = 3`, `MIN_COLS = 10` and splits evenly below twice the minimum.
  New panes take focus, matching tmux/herdr.
- **Closing the last pane closes its tab; closing the last tab leaves an empty
  space.** Rejected: tmux's cascade (last pane kills the window, last window kills
  the session). Our server lifecycle ends at `CloseSpace`/`Shutdown` with live-shell
  guards, so the tree must not close spaces as a side effect.
- **Detach is a held-open `WatchControl` reply.** `TakeControl { client }` swaps the
  holder and wakes a `Notify`; a watcher whose client is no longer current gets
  `Detached`, otherwise it waits. Rejected: a persistent attach connection with
  server-initiated messages (breaks the one-request-one-reply framing this server
  shares with `session::control`) and client polling (never a notice).
- **Overlap is exact path equality** (`/tmp` vs `/tmp/` differ). Rejected:
  canonicalisation, which needs filesystem access the pure layer must not have.
- **Sessions ride as plain data** (`current_session` + `previous_sessions`,
  `SetSession` pushes the old id down). Hosting is ticket #4, `/new` is #8.
- **Legacy `CreatePane`/`ClosePane` keep working and bypass the control check.**
  The ticket #3 tests never take control, so gating everything would break them;
  the TUI uses the gated tab ops. The legacy pane joins the focused tab (fresh tab
  when none), splitting the focused pane vertically when occupied.

## What this version does not do (and who does it)

- **No border width.** Rectangles tile the full total; the TUI (ticket #6) owns the
  one-row/column dividers and adjusts before drawing. Zoom, mouse drags and scrollback
  routing also wait there.
- **No agent tools, pane kinds, typing priority or chat pane** (ticket #7, #8):
  reads/writes here are plain `SendInput`/`ReadSnapshot` with no permission layer.
- **NAIVE, labeled in code:** fixed minima (not measured from the program inside);
  exact-match overlap; counters for ids; every tab fills the whole terminal size
  (background tabs are resized too, which is cheap and keeps them correct when shown).
- **Next to break:** canonicalising folders, persisting layout across restarts
  (parent spec: out of scope), and per-pane PTY size reads back into the protocol —
  today `stty size` in the test proves the kernel side while `GetLayout` proves the records.
