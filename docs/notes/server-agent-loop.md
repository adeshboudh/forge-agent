# Agent loop inside the server (ticket #4)

Read 2026-12-15 from the repo itself (`src/session/control.rs`,
`src/agent/runtime.rs`, `src/server.rs`, `src/detach.rs`, `src/attach.rs`)
and from `docs/notes/server.md`. I did not read pi/Codex sources for this
note; claims about them are general knowledge, flagged where they appear.

## The problem

Headless `forge "prompt"` runs the loop in the CLI process (or in a
per-session worker for `--detach`). Shells outlive the terminal because the
per-user server owns them (ticket #3, ADR 0001), but sessions do not: closing
the terminal kills a foreground run, and each detached session owns its own
socket. `ps`/`attach`/`cancel` work by reading files and talking to those
sockets. The goal is one owner for everything: the server hosts each session's
loop as a task, the CLI only renders events.

## What other systems do

- **Our own `session::control`** (read): no daemon; the worker listens beside
  its log. One JSON line per request, `send` (fire-and-forget) plus `ask`
  (with reply). Liveness is a connect succeeding. Approvals are a pending map:
  the runtime logs `approval.required` before waiting, so an early answer is
  stored, not dropped. `detach::start` spawns the worker detached, then polls
  the socket until it answers. This ticket copies all three ideas into the
  server.
- **tmux** (probed behavior, not source): one server per user, clients attach
  freely, panes survive disconnects. Our server does the same for sessions:
  a run survives the viewer leaving, and a second viewer replays from the log.
- **Codex CLI** (general knowledge, not verified): TUI and agent live in one
  process, so no protocol is needed. We rejected that shape in ADR 0001:
  closing the terminal must stop nothing.

## Our choice and the rejected alternative

One synchronous JSON-lines protocol on the existing server socket, every
request answered (same `op`/`reply` shape as `control.rs` and `server.rs`).
New requests: `start_session`, `list_sessions`, `subscribe` (poll new events
since an offset), `approve_session`, `say_session`, `cancel_session`. Polling,
not push: `subscribe` returns `events` plus `done`, and the CLI polls. The
server holds each live loop in a `SessionHost` map (new module
`src/server_sessions.rs`); each loop runs as a tokio task behind a
`catch_unwind` boundary, so a panic becomes an `error` event plus `run.end`
and the server and other loops keep running.

Session logs stay JSONL, one event per line, in `sessions/` under the state
dir. `list_sessions` reads the same files as `forge ps` does today (via
`session::list`), so file viewers and the server agree; the server holds the
file lock while a loop runs, which is exactly what `session::state` already
uses to report running vs waiting vs done. Resume reopens the same file and
appends, so on-disk format and `answer_dangling_calls` behavior are unchanged.

Provider wiring stays out of `src/agent/`: the host builds a `Runtime` with a
`Switchboard`-style `Arc<dyn LlmProvider>` resolved from the server's own
selection/credentials files plus its environment (same precedence as the CLI).
The `model`/`mode`/`context_window`/`cwd` for the run travel in
`start_session`; keys never cross the socket. For tests the host takes an
injected fake provider (`serve_with`), so the new tests drive a real server
with a real client and assert on the event trace.

Rejected: keeping one socket per session plus a supervisor. That keeps the
old workers but every pane tool then crosses two sockets, and two processes
would own one space. One server, one socket, one owner (ADR 0001).

## What this version does not do (and who does)

- **No push stream.** `subscribe` polls. A broadcast or socket-push stream
  waits for the TUI (tickets #5/#6), which needs live deltas without polling.
- **No tabs/splits/layout** (ticket #5), no TUI, no pane tools for the agent
  (ticket #7), no chat pane (ticket #8). The chat (`forge` with no prompt)
  stays local; only `forge "prompt"` (foreground and `--detach`) moves to the
  server.
- **No terminal forwarding.** The loop keeps its own `Ptys` for the agent's
  `pty_*` tools, but viewers do not get `terminals`/`read`/`type` over the
  server yet; that arrives with pane tools. (2026-12-16, ticket #13: done —
  `tools::pty` and `session::terminals` are deleted and pane tools forward
  everything.)
- **NAIVE, and labeled in code:** the server resolves providers from its own
  environment at start time, so a key exported after the server started is
  invisible until restart; session ids are timestamp-pid (same as today);
  polling `subscribe` every 100 ms; the daemon log is never rotated.
