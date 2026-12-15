# Sub-agent panes (ticket #11)

Read 2026-12-16 from the repo itself (`src/server.rs`, `src/pane.rs`,
`src/pane_kinds.rs`, `src/pane_tools.rs`, `src/workspace_tui.rs`,
`src/tools/dispatcher.rs`, `src/security/permissions.rs`), from
`gh issue view 11` and its parent #1, from `docs/notes/pane-kinds.md` and
`docs/notes/pane-tools.md`, and from herdr's `--help` output on this machine
(`pane process-info`, `report-agent`, `send-text`). Not read: any agent CLI's
internals, tmux/herdr source. Claims about their internals below are flagged,
not cited.

## The problem

The main agent can start another agent program in a pane and give it a task,
but forge governs nothing inside that pane: no reporting protocol, no output
contract, just a screen. Three things have to hold anyway. The person must see
that the pane is outside control (a marker, not a mode). The approval that
starts one must say so (the rule itself does not change). And the main
agent's writes there must never lose to the person's keystrokes, because the
thing on the other side is a peer, not a shell prompt.

## What other systems do

- **herdr** (help text read): splits the problem in two. `pane process-info`
  reads the observed side, while `report-agent` (idle/working/blocked) lets
  the *agent* declare its own lifecycle state. Declaration covers what
  observation cannot (a renamed binary), but it trusts the reporter.
- **tmux** (man page, via `pane-kinds.md`, not re-read): `pane_current_command`
  reports the observed foreground command and stops there. No marks, no
  labels, no typing rule.
- **pi / Codex delegation skills** (via our notes, not re-read): the pattern
  this ticket copies for hand-off -- the starter writes a brief file, points
  the sub-agent at it by path, and reads back a report file. The files are
  the channel; the harness provides none.

Where the designs split: herdr trusts a standing lifecycle feed from the
agent; we trust one sticky bit set by whoever had evidence (the observer or
the starter) and never cleared by anyone. A feed can lie every tick; a latch
can only over-mark, and over-marking fails safe (a shell misread as a
sub-agent loses the typing grace, nothing else).

## Our choice and the rejected alternative

New module `src/sub_agents.rs` owns two sentences: when a program name counts
as an agent (`pane_kinds::is_agent_name` over the default table plus
`[agents] names`) and what the approval says (`ungoverned_note`). Everything
else is a hook:

- **Marker:** `Pane::mark_ungoverned`, sticky by construction (no unsetter,
  and `is_agent_exempt` stays true once marked). Set at creation when the
  program name matches, in the kinds poll when observation or a starter's
  label says agent, and in `SetPaneLabel` when a label lands. Clearing the
  label cannot unmark. Reported as additive `ungoverned` on `PaneKindInfo`
  (`#[serde(default)]`, so old replies still parse), shown as "ungoverned"
  in the agents list and pane titles. The model has no tool that reaches the
  marker or the label: labelling rides the server op, never a tool.
- **Permission:** `Tool::approval_note` (default `None`, delegated through
  the blanket impl from typed args) lets `pane_create`/`pane_run`/`pane_split`
  name the missing governance when the program matches; `dispatcher::check`
  appends it to the `Ask` reason only. `Deny` in plan is untouched.
  Rejected: a new risk level or a per-tool permission table -- the existing
  `ExternalEffect` classification already says ask-in-work-and-full,
  deny-in-plan, and duplicating it would be a second rule to drift.
- **Typing:** no new rule. `check_agent_write` already honors the exempt
  flag; marking sets it, including late discovery in the kinds poll.
- **Detection extension:** the reader now also records the script a process
  runs (`argv[1]` when `argv[0]` is a shell/interpreter, `argv[2]` behind
  `env`), for both the foreground and the pane root. A plain
  `#!/bin/sh` script named `codex` execs to `sleep` with no trace of the
  name in comm or `argv[0]` (verified against `/proc`); without this the
  ticket's own fake would not classify. NAIVE, labeled: a data file handed
  to an interpreter reads as a program when its name collides.
- **Skill:** `.forge-agent/skills/delegate/SKILL.md` (26 lines): brief file,
  path pointers, run in a pane, wait for the report file, read only it --
  and plainly that forge has no reporting channel.

Rejected: a `pane_label` model tool so the starter can label at creation.
It would need a no-clear rule of its own to satisfy "no tool removes the
label", and creation-time marking by program name plus the server op already
cover both marking paths without widening the model's surface.

## What this version does not do

- **NAIVE, labeled in code:** interpreter list is a fixed table; `env VAR=x
  prog` skips assignments heuristically; script detection covers only the
  foreground and the root, not middle children.
- The marker can over-mark (a shell script that happens to share an agent's
  name) and never un-marks; the cost is a lost typing grace and an
  "ungoverned" tag, both visible.
- No reporting protocol on purpose: briefs and reports are files by skill
  convention. When a real channel arrives, this note is where its shape
  gets argued.

## Verification

- `cargo test --test sub_agents` 6/6: fake `codex` shell script through the
  real server and real panes with the fake provider -- marker present and
  surviving label clear, agents list shows it, approval reason names the
  ungovernable agent with required-before-decision ordering in the trace,
  plan denies with no question, shell keeps the 2-second rule while the
  sub-agent pane takes writes, late `exec` into the agent marks too, and
  the shipped skill loads.
- `cargo test --lib pane_kinds` (incl. 3 new), existing `pane_tools`,
  `pane_kinds`, `server` suites re-run at the end.
