# Chat pane in the workspace TUI (ticket #8)

Read 2026-12-16 from the repo itself (`src/server.rs`, `src/tree.rs`,
`src/workspace_tui.rs`, `src/chat.rs`, `src/connect.rs`, `src/render.rs`,
`docs/notes/server.md`, `docs/notes/workspace-tui.md`,
`docs/notes/workspace-tree.md`, `docs/notes/pty-pane.md`,
`docs/notes/steering.md`) and from the issue text (`gh issue view 8`,
`gh issue view 1`). Not read: herdr/zellij/tmux source, Codex internals,
Claude Code internals. Claims about those are general knowledge, not citations.

## The problem

The workspace (ticket #6) draws server-owned shells but has no chat: plain
`forge` still needs `--resume`/`--model` to avoid the old line chat, approvals
live in `forge attach`, and a first run with no key has nowhere to go. The
chat must become a pane -- first in the first tab, movable, splittable and
closable like any other -- streaming replies, tool calls and results, approvals
as a dialog (approve or deny with a reason), queued messages, `/connect`,
`/login`, `/logout`, `/new`, `/help`, Ctrl-C to cancel, and the connect flow
when keyless. It is driven by server-hosted sessions (ticket #4), never a local
loop, and closing it must not kill the session.

## What other systems do

- **Our own line chat** (`src/chat.rs`, read): one process, one session, each
  line a run; Ctrl-C cancels the run, Ctrl-C at the prompt leaves; `/connect`
  and `/logout` never reach the runtime (a key must never become an event).
  Reused directly: the `Input`/`Accounts` contracts and the `Connections` flow
  moved to `forge::chat_shared` so both chats share them.
- **Our own steering** (`docs/notes/steering.md`, read): pi queues until the
  turn boundary, Codex preempts the stream; we drain at the top of the turn
  like pi, cancel clears the queue like Codex, deny-with-reason is `say` then
  `approve(false)` in that order (the pty-pane race: two connections have no
  order unless the first is acked).
- **Our own server** (`docs/notes/server.md`, read): one JSON line per request,
  every request answered; `subscribe` polling, not push. The chat polls the
  same way, so no new framing.
- **Our own tree/TUI** (`workspace-tree.md`, `workspace-tui.md`, read): the
  tree holds only ids and ratios; the TUI draws full grids per tick and routes
  every key to the focused shell. The chat reuses both: ids stay in the tree,
  the kind lives server-side, and the TUI routes chat bytes locally.
- Not read for this ticket: mouse (#9), agents list (#10). Their kinds
  (observed shell/command/server/agent) are deliberately a different axis from
  ours (shell vs chat: PTY or not).

## Our choice and the rejected alternative

- **Kind without touching the tree.** `tree::Node::Pane` still holds only an
  id; `server::Space` adds `chat_panes: HashSet<String>`, `LayoutPane` gains
  `kind: PaneKind` (default shell, so old JSON still decodes), and
  `CreateChatPane` places or splits like the legacy shell path. Resize skips
  chat (no PTY), close forgets the id, live-shell guards ignore it, and
  `SendInput`/snapshot/formatted refuse chat ids with a clear message.
  Rejected: a `Node::Chat` variant or a `kind` field in the tree -- it touches
  every match in `tree.rs` and collides with ticket #10's observed kinds.
- **Chat state in `forge::chat_pane`, thin hooks in `workspace_tui`.**
  Transcript, input (end-only), approvals, slash parsing and the `/connect`
  channel flow live in the new module; `workspace_tui` only routes focused
  chat bytes, polls `subscribe`, drains connect output and draws. Rejected: a
  second run loop in the binary -- it would duplicate polling, sizing and
  takeover.
- **Approval answers are lines when an approval is open.** `y` approves,
  anything else denies with that text as the reason (`n` alone denies
  without one); deny-with-reason is `say` then `approve(false)`, awaited in
  order. Rejected: single-key `y`/`n`/`i` modes -- they fight the input line
  the chat already needs.
- **`/connect` reuses `Connections` via channels.** The same flow as the line
  chat runs in a task fed by the pane; `next_secret` sets `is_secret` (no echo)
  and shows its prompt through the output channel. Rejected: a TUI-specific
  picker -- it would duplicate the provider/model/qualify logic the line chat
  already teaches.

## What this version does not do

- NAIVE, labeled in code: input is end-only (no arrows/history); transcript is
  bounded in memory with no scrollback view (mouse wheel is #9); one chat per
  space; full grids per tick, no diffs; new tabs are shell-only (only `tab-1`
  auto-grows chat + shell, so old workspace tests still pass).
- Old code stays: `forge tui`, the fleet/watch views and the line chat still
  build and pass; plain `forge` with piped stdout keeps the old chat.
  Ticket #13 deletes them. (2026-12-16, ticket #13: deleted, see
  `docs/notes/old-tui-parity.md`.)
- Next to break: per-pane PTY size reads, restoring layout after the server
  stops (parent spec: out of scope), and the agents list (#10) which will show
  sessions beside shells.
