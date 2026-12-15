# One per-user server over a Unix socket (ticket #3)

Read 2026-12-15 from the repo itself (`src/session/control.rs`,
`src/detach.rs`, `src/pane.rs`, `docs/adr/0001-one-server-hosts-everything.md`)
and from tmux 3.8 installed locally (probed `new-session -d`,
`list-sessions`, `kill-server` behavior; socket layout from its `--help`
and the created socket dir). I did not read tmux's source or Codex's
app-server source; anything claimed about their internals below is flagged
as general knowledge, not a citation.

## The problem

Shells must outlive the terminal, and the person and the agent must read the
same screen. The old design put one listener in each session worker
(`session::control`): every detached session owned its own socket, and a
session that was never detached had no socket at all. That gives N sockets
for N sessions, no place to own shells that belong to no session, and no
answer to "start on the first forge, stop when nothing is left". The new
design needs one process that owns everything and a protocol for asking it
things.

## What other systems do

- **Our own `session::control`** (read): no daemon; the worker listens beside
  its log. One JSON request per line, fire-and-forget `send` plus an answering
  `ask` for the terminal reads. Liveness without pid files: a connect that
  fails refused/not-found means "not running", and the listener unlinks a
  stale file before binding (safe there only because the caller holds the
  session lock). `detach::start` spawns the worker detached, then polls the
  socket until it answers. This ticket copies all three ideas.
- **tmux** (probed behavior, not source): one server per user (socket under
  `/tmp/tmux-<uid>`), clients attach/detach freely, panes survive every
  client disconnect, `kill-server` stops everything. `new-session -d` starts
  detached work the same way our `server start` does. Where we differ on
  purpose: tmux restores nothing either by default and multiplexes terminals;
  our server will also own agent loops (ticket #4) and speak screen text to
  the model, which tmux's byte stream cannot do.
- **Codex CLI** (general knowledge, not verified for this note): the TUI and
  the agent live in one process, so its "protocol" is function calls. We
  rejected that shape with ADR 0001: closing the terminal must stop nothing,
  so the owner of the shells cannot be the process drawing the screen.

## Our choice and the rejected alternative

One synchronous JSON-lines protocol over a Unix socket at
`<state>/server.sock`, every request answered (`op`/`reply` tags, same style
as `control.rs`), with a `Client` library shared by the tests and the CLI.
State is an in-memory map of spaces to panes; panes are `Arc<Pane>` so a
pane outlives any client by construction. Lifecycle: `forge server start`
is idempotent (`ensure_running` probes, spawns `--server-daemon` detached
via `setsid`, polls until it answers), `stop` is forced shutdown, `status`
is a probe plus counters. The server exits when the last space closes; the
"are you sure" question is the client's job, built from `ListSpaces` pane
`running` flags and enforced by `force` on `CloseSpace`/`Shutdown`.

Rejected: keeping one socket per session and adding a supervisor that tracks
them. That keeps the old workers but every pane tool then crosses two
sockets (worker to supervisor to shell), and two processes would own one
space. One server, one socket, one owner.

## What this version does not do (and who does it)

- **No persistence.** IDs are counters (`space-1`, `pane-1`) and restart from
  1; layout is not restored. Parent spec says layout restore is out of
  scope entirely.
- **Existence is liveness, except where measured.** `Pane::is_running`
  (new, via `try_wait`) backs the close guards and `ListSpaces`; richer
  pane kinds (shell/command/server/agent, idle vs busy) come with the agent
  tools (parent spec, pane-tools step).
- **Input is UTF-8 text.** Raw keys, mouse and the prefix key wait for the
  TUI (tickets #5/#6); that is also when `ensure_running` gets called from
  the interactive entry points -- this ticket wires it into `server start`
  only, so headless runs and `ps` never spawn a server as a side effect.
- **NAIVE, and labeled in code:** counters instead of stable ids; the daemon
  log is never rotated (same as the worker's `.err`); shutdown drops panes
  without asking (the asking is the client's `force`, and `server stop`
  means it).
