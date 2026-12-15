# Pane kinds and the agents list (ticket #10)

Read 2026-12-16 from the repo itself (`src/server.rs`, `src/pane.rs`,
`src/workspace_tui.rs`, `docs/notes/server.md`, `docs/notes/emulator.md`),
from tmux 3.8 installed locally (its man page's `pane_current_command` row,
not its source), from herdr's `--help` output on this machine
(`pane process-info`, `report-agent`, `report-metadata`), and from the
`portable-pty` 0.9.0 source in the cargo registry (`process_group_leader`
is `tcgetpgrp` on the PTY fd). Not read: any agent CLI's internals, tmux or
herdr source. Claims about their internals below are not cited.

## The problem

The agents box (bottom-left, reserved by ticket #6) and the pane titles need
to answer "what is this pane running" and "is it doing anything". Nobody
declares it: a shell becomes a command the moment someone presses enter, a
command becomes a shell when it exits, and a shell with a dev server behind
it is a server. So the answer has to be re-observed on every read, from the
kernel, not from anything the pane claims about itself -- with one escape
hatch, because observation has blind spots a label does not.

## What other systems do

- **tmux** (man page read): `pane_current_command` reports the foreground
  command of each pane, observed from the terminal. That is our foreground
  half: `process_group_leader()` (read in the `portable-pty` source) is
  `tcgetpgrp` on the PTY master fd, and `/proc/<pid>` gives the comm and
  cmdline behind the group id. Where we differ: tmux stops at the command
  name. It never asks about listening ports, idle time or agent-ness, and it
  has no label override.
- **herdr** (help text read): splits the problem in two. `pane process-info`
  reads the observed side, while `report-agent` (idle/working/blocked) and
  `report-metadata` (title, display agent) let the *agent* declare its own
  lifecycle state. Declaration covers what observation cannot (a renamed
  binary, a wrapper script), but it trusts the reporter. Where we differ on
  purpose: forge observes first and only lets the starter's label override,
  never replace -- the label is one string set through the server, not a
  standing lifecycle feed, because this ticket has no agent pane tools yet
  (ticket #7) to keep such a feed honest.
- **Rejected:** asking each pane's program (OSC 133 shell integration, like
  tmux's `pane_command_*` rows). It needs program cooperation -- stock `sh`
  in a test pane would report nothing, and every server-level test would
  need a cooperating shell. Kernel facts work for any program.

## Our choice and the rejected alternative

Pure `classify` in `src/pane_kinds.rs` over caller-supplied `PaneFacts`
(kind from label, foreground name, root name, ports; state from
aliveness + quiet time), plus a thin Linux-only `read_facts` from `/proc`
(foreground group -> member pids via `stat` pgrp, comm/cmdline, tree
descendants via ppid, socket inodes via fd symlinks matched against
`/proc/net/tcp{,6}` LISTEN rows). Detection is polled on request
(`PaneKinds`), not by a background thread: kinds are read when the TUI asks,
so there is no cache to go stale and no thread to join on shutdown, at the
cost of one `/proc` scan per pane per tick.

Order, most specific first: non-empty label -> Agent; foreground
comm/argv0 in the agent table (defaults `claude`, `codex`, `opencode`,
`pi`, `agy`, extended by `[agents] names`) -> Agent; the pane *root* in the
table -> Agent (an agent's own listener does not make it a server); any
listening port in the tree -> Server with the lowest port; else the
foreground name is a shell -> Shell, anything else -> Command. Idle is quiet
for N seconds (default 10, `[agents] idle_after_secs`); config leniency is
deliberate (missing/unparseable -> defaults) because kinds poll every tick
and one typo must not blank the agents list -- full `forge config check`
validation is ticket #12's.

Rejected: a background watcher thread pushing kind changes. It would need a
change-feed protocol on top of the one-request-one-reply socket framing the
server shares with `session::control`, plus per-pane debounce so a `sleep 1`
does not flap the list. Polling reuses the existing framing and the TUI
already polls screens at the same rate; the extra cost is one small reply.

## What this version does not do

- **NAIVE, labeled in code:** a pipelined foreground group classifies by its
  leader (or oldest member); "quiet" is output silence, so a pane waiting on
  input reads idle -- "blocked" detection is out of scope per the ticket.
- **Known blind spots** (acceptance criterion): a script that never listens
  is not shown as a server (no socket, no port); a renamed binary is not
  matched (the label exists for exactly that case); comm is kernel-truncated
  to 15 bytes (argv0 is checked too, but a truncated comm plus a misleading
  argv0 still fools the table); ports only cover the local tree (no remote
  forwards); non-Linux builds report `Unknown` (reader is `/proc`-only).
- TUI: the agents box lists the main agent plus every agent pane with state
  and every server pane with port; clicking it is ticket #9's. The pane
  carries the label setter; creation-time labels ride with the agent pane
  tools (ticket #7).
- Old code stays: `PaneInfo.running` is untouched; `PaneKinds` is additive.

## Verification

- `cargo test --lib pane_kinds` 17/17 (fabricated facts, stat/tcp/socket/
  tree parsers, config extension).
- `cargo test --test pane_kinds` 7/7 real server + client + children: shell
  prompt -> shell, direct `sleep` -> command, `python3 -m http.server` on an
  ephemeral port -> server with that port, copied-`sleep`-named-`codex` ->
  agent, label set/clear flips shell -> agent -> shell, `true` -> exited,
  unknown ids error.
