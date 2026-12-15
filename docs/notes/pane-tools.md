# Agent pane tools (ticket #7)

Read 2026-12-16 from the repo itself (`src/server.rs`, `src/server_sessions.rs`,
`src/pane.rs`, `src/tools/pty.rs`, `src/security/permissions.rs`,
`docs/notes/server.md`, `docs/notes/emulator.md`, `docs/notes/workspace-tree.md`,
`docs/notes/pty-pane.md`), from `gh issue view 7` and its parent #1, and from
`herdr pane --help` / `herdr workspace --help` on this machine (herdr 0.1.x).
I did not read herdr's or tmux's source, nor Codex's app-server internals;
anything about their internals below is flagged, not cited.

## The problem

The main agent's loop runs inside the server (ticket #4) and must drive panes
in its own space the way the person does: open a tab, run a program, split,
type, read the screen, wait for a pattern or quiet, close. The old `pty_*`
tools cannot do this: their terminals belong to a session process, die with
it, run with `TERM=dumb`, and are invisible to the person. The replacement
has to satisfy boundary 3 (every call through validation, permission, execute,
record), the three permission modes, space isolation, and the human-against-
agent typing rule, all without disturbing the TUI ticket (#6) being built in
parallel on the same two files.

## What other systems do

- **herdr** (help text read): `pane send-text` and `pane send-keys` are *two*
  commands (literal text vs key presses), plus `pane run` (run a command in a
  pane), `pane read`, `pane wait-output`, `pane split/resize/close`, and a
  `report-agent` / `release-agent` pair for pane agent-lifecycle authority.
- **Our own `tools::pty`** (read): one `pty_write` carries both text and the
  implicit "just poll" empty write; typing needs approval in work mode because
  it is as powerful as `bash`.
- **Codex CLI** (via `pty-pane.md`, not re-read): no human stdin found; live
  output is transient, never an event. We follow the same rule: snapshots are
  tool results, not log events.
- **tmux/herdr layout** (via `workspace-tree.md`, not re-read): directional
  splits with ratios. Our tree already speaks that language.

Where the designs split: herdr's agent authority is an explicit
reported/released lifecycle state; ours (this ticket) is a single boolean
hook (`Pane::agent_exempt`, default off) that ticket #11 will set when it
detects sub-agent panes. And herdr separates text from keys at the protocol
level, while we take one `text` field where keys are escape bytes.

## Our choice and the rejected alternative

Eight tools in a new module (`src/pane_tools.rs`), bound to one space at
registration: `pane_list/read/wait` plus
`pane_create/pane_run/pane_split/pane_send/pane_close`. The space comes from
`StartSession { space }` into the session's registry, never from model
arguments, so no tool can name another space; cross-space pane ids fail
lookup with "no such pane". The server implements the backend over its own
pane map (`ServerPanes`, a `Weak<State>` so the tools cannot keep a dead
server alive), bypassing the controlling-client check: the agent is not a
client fighting over sizes, and gating splits on TUI control would refuse
legitimate agent layout work.

- **Permissions:** reads are `ReadOnly` (free everywhere); writes are
  `WorkspaceWrite` (deny in plan, ask in work, allow in full). Rejected:
  `ExternalEffect` like `bash`, which would also ask in full mode and
  contradict story 32 ("allowed in full mode").
- **Typing priority:** `Request::SendInput` gains `source` (`person` default,
  so old clients keep working); person bytes stamp `Pane::last_person_input`,
  agent bytes go through `check_agent_write`'s 2-second window with a
  "retry in a moment" error. The check lives in `pane_tools` so the socket
  path and the tools share it. Only `pane_send` injects bytes into an
  existing pane, so only it checks; new panes have no keystrokes to collide
  with, and close/split already ask as commands.
- **Removed, not moved:** `pty_*` leave the model registry (both
  server-hosted and local paths). The module stays compiled, marked
  `NAIVE: dead until ticket #13`, because the old watch/TUI still reads
  terminals through `session::terminals` and deleting it now would force
  edits into ticket #6's files. (2026-12-16, ticket #13: deleted, see
  `docs/notes/old-tui-parity.md`.)

Rejected: tools calling back over the socket (`Client` loopback). It would
keep `server.rs` smaller still, but splits would hit the controlling-client
check whenever the TUI holds control, and every tool call would pay a socket
round trip to reach memory it already shares a process with.

## What this version does not do (and who does it)

- **NAIVE, labeled in code:** one `text` field for text and keys (herdr
  splits them; escape bytes are documented instead); `pane_wait` matches a
  substring, not a regex; quiet means the visible text is unchanged;
  `pane_create`/`pane_run` place panes the legacy way (focused tab, vertical
  half) with no direction control; bindings are in-memory, so a session
  resumed after a server restart runs spaceless until rebound.
- **Ticket #11** sets the exempt marker from real agent-pane detection and
  owns the delegation skill; **ticket #13** deletes `tools::pty`, the
  `session::terminals` trait, and the pruned `tests/pty.rs` scaffolding with
  the old TUI. **Ticket #6** (parallel) sends `Person` input and never sees
  these tools change its files beyond the one new protocol field.
