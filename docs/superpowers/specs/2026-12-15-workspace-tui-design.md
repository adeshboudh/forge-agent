# Spec: forge workspace, one screen with spaces, tabs and panes

> **Parked (2026-12-16).** Not being built. The workspace, spaces, tabs and panes were implemented on `feat/workspace` (tag `parked/workspace-tui`) and then set aside to focus on the agent and its TUI. `feat/rust-core` has the single-agent `forge tui` instead. See ADR 0001, also parked.

Status: parked (it was approved and built on feat/workspace, then set aside). Vocabulary is in `GLOSSARY.md`; the process decision is `docs/adr/0001-one-server-hosts-everything.md`.

## Problem Statement

Forge today is three separate surfaces: a line chat, a read-only fleet view, and background terminals the model can start but a person only sees as text. A person cannot watch the agent and the dev server it started on one screen, cannot type into those terminals, and loses them when the terminal window closes. The model also cannot see what the person sees, so it cannot help with a half-typed command or a full-screen program.

## Solution

One full-screen app. Running `forge` opens the **space** for the current folder. A space has **tabs** in a top bar, and each tab splits into **panes**. A pane is a real shell, the chat, or another agent's program. The person and the main agent share the panes and see the same screen. A single long-lived **server** owns everything, so closing the terminal stops nothing. Keyboard and mouse both work.

```
┌ spaces ──────────┬ [ 1 chat ] [ 2 server ] [ 3 codex ] [ + ] ─────────┐
│ ▸ forge-agent    │ ┌───────────────────────┬────────────────────────┐ │
│   forge-agent #2 │ │                       │ $ cargo run            │ │
│   shop-api       │ │  chat pane            │ listening :3000        │ │
│   [ + space ]    │ │                       │                        │ │
├ agents ──────────┤ │                       ├────────────────────────┤ │
│ ● main   working │ │                       │ $                      │ │
│ ◐ codex  idle    │ └───────────────────────┴────────────────────────┘ │
│ ○ pane 4 exited  │                                                    │
└──────────────────┴────────────────────────────────────────────────────┘
  cpu 12%  ram 6.1G                                       space: forge-agent
```

## User Stories

1. As a developer, I want `forge` to open the space for my current folder, so that I land where my work is.
2. As a developer, I want a space created automatically the first time I run `forge` in a folder, so that I need no setup.
3. As a developer, I want several spaces open at once, including on the same folder, so that I can work on more than one project or task together.
4. As a developer, I want a warning on both spaces when two overlap on one folder, so that I notice two agents may edit the same files.
5. As a developer, I want spaces listed top-left, so that I can switch with a click.
6. As a developer, I want tabs in a top bar, so that I can keep chat, a server and other work apart.
7. As a developer, I want to split a tab into panes, so that I can see several things at once.
8. As a developer, I want to resize panes by dragging their borders, so that I can give space to what matters.
9. As a developer, I want to type into any shell pane directly, so that I can use it like a normal terminal.
10. As a developer, I want colours, cursor movement and full-screen programs to work in a pane, so that I can run vim, htop and test runners.
11. As a developer, I want the mouse to reach programs in panes that use it, so that mouse-aware tools still work.
12. As a developer, I want the chat to be a pane I can move, split and close, so that the layout is mine.
13. As a developer, I want a server I started through the agent to keep running when I close the terminal, so that long jobs survive.
14. As a developer, I want `forge` to reattach to the same spaces later, so that I resume where I left off.
15. As a developer, I want a second terminal attaching to take over the first and tell it, so that two terminals never fight over pane sizes.
16. As a developer, I want the server to start on the first `forge` and exit when the last space closes, so that I never manage it by hand.
17. As a developer, I want to be asked before closing a space that has live shells, so that I do not kill a running job by accident.
18. As a developer, I want `forge server stop`, so that I can stop everything on purpose.
19. As a developer, I want a prefix key (default Ctrl+Space) for forge commands, so that every other key reaches the focused pane and nothing collides with tmux.
20. As a developer, I want to press the prefix twice to send it to the pane, so that programs that need that key still get it.
21. As a developer, I want every action to have a name and a key in one table, so that the key help always matches what the keys do.
22. As a developer, I want to rebind keys in my config and check the file with `forge config check`, so that a typo gives a clear message.
23. As a developer, I want `forge config default` and `forge config reset-keys`, so that I can start over.
24. As a developer, I want to click panes, tabs, spaces and agents to focus them, so that I need not memorise keys.
25. As a developer, I want the mouse wheel to scroll a pane's history, so that I can read earlier output.
26. As a developer, I want to drag to select text in a pane and have it copied, so that I can copy from a terminal inside forge.
27. As a developer, I want Shift-drag to use my terminal's own selection, so that I have a fallback.
28. As a developer, I want `mouse_capture = false`, so that I can work keyboard only.
29. As a developer, I want the terminal restored after a crash or panic, so that my shell is not left in a broken mode.
30. As the main agent, I want to read any pane in my own space, so that I see what the person sees.
31. As the main agent, I want to start a program in a pane, send text and keys, read the screen and wait for a pattern or for quiet, so that I can run servers and drive tools.
32. As a developer, I want the agent's writes to a pane to ask me in `work` mode, be forbidden in `plan` mode and be allowed in `full` mode, so that panes follow the same permission rules as every other command.
33. As the main agent, I want no access to panes in other spaces, so that spaces stay separate.
34. As a developer, I want the agent's write rejected with a readable error if I typed in that shell pane in the last 2 seconds, so that it never garbles my command.
35. As the main agent, I want my writes to an external agent's pane never rejected, so that I can hand it work while the person watches.
36. As the main agent, I want `bash` kept for one-shot commands, so that short commands keep saved output and an exit code.
37. As a developer, I want other agent CLIs (Claude Code, Codex, OpenCode, Pi and others) to run in panes the main agent opens, so that I can delegate work.
38. As a developer, I want those panes marked as outside forge's control, and starting one to ask me in `work` mode, so that I know forge cannot govern what they do.
39. As a skill author, I want to write the hand-off and reporting for external agents as a skill using files, so that forge needs no reporting mechanism.
40. As a developer, I want the agents list bottom-left to show the main agent and every agent pane with running, idle or exited, so that I see who is busy.
41. As a developer, I want a pane running a server to show its port, so that I can see what is listening.
42. As a developer, I want the table of agent program names in my config, so that I can add a new agent CLI.
43. As a developer, I want `forge "prompt"` to stay headless and print events, so that scripts and tests keep working.
44. As a developer, I want `forge ps`, `forge attach` and `forge cancel` to keep working against the server, so that I can inspect and stop sessions from a script.
45. As a developer, I want `forge --version`, `--help`, `update` and `completion <shell>`, so that forge behaves like other CLIs.
46. As a developer, I want `forge doctor` to check config, state-directory permissions, the server socket, credentials, provider reachability, mouse, colour and clipboard support, and the installed against the latest version, so that I can diagnose problems.
47. As a developer, I want `forge server start|stop|status|reload-config`, so that I can manage the server.
48. As a developer, I want a new session in a space with `/new` while old ones stay resumable, so that I can restart a conversation and keep history.

## Implementation Decisions

- **Server.** One per user. It hosts spaces, tabs, panes, shells, terminal emulators and agent loops. Agent loops run as tasks behind a catch boundary, so one failing loop cannot take the shells down. This overturns the earlier "no daemon" design (ADR 0001).
- **Space and session.** A space is a folder plus its tabs, panes and one main agent. A space has one current session; `/new` starts another and old ones stay resumable. Sessions remain JSONL events; live screen content is not an event.
- **Lifecycle.** Starts on the first `forge`. Exits when the last space closes, asking first if shells are live. Closing a terminal never stops it. One controlling client at a time; a second takes over and the first is told. The controlling client sets pane sizes.
- **Emulated pane.** Each pane holds a real PTY plus a terminal emulator whose screen grid is the single truth: rendered for the person, serialised as text for the model (visible grid, bounded scrollback tail, cursor position, no ANSI, taken at call time). The emulator is a crate chosen before the first step by reading `vt100` and `alacritty_terminal`. This reverses the earlier "no emulator, `TERM=dumb`" note, which gets a dated correction.
- **Agent tools.** Pane tools replace the long-lived terminal tools: create, split, run, send text or keys, read screen, wait (text pattern, or quiet for N seconds, with timeout), close. `bash` stays for one-shot commands. Reads are free inside the agent's own space. Writes and runs count as commands and go through the permission engine. Never another space.
- **Human against agent typing.** In a plain shell pane an agent write within 2 seconds of a human keystroke is rejected with a readable error. In an external agent's pane the main agent's writes always go through.
- **External agents.** Forge starts other agent CLIs in panes using the pane tools. Hand-off and reporting are skills (briefs and reports as files, context pointers). Forge has no reporting command. Their panes carry a permanent marker that forge does not govern them, and starting one asks in `work` mode.
- **Pane kinds** are observed: foreground process (the PTY's foreground process group and its `/proc` entry), listening ports (socket inodes in the pane's process tree), output activity, and an optional label from the starting agent. Kinds: shell, command, server, agent. The agents list shows agent panes; a server pane shows its port. The agent-name table is in config with defaults for `claude`, `codex`, `opencode`, `pi`, `agy`. States in the first version: running, idle (quiet for N seconds), exited. Known blind spots: a script that never listens is not shown as a server; a renamed binary is not matched. "Blocked" detection is deferred.
- **Keymap.** One built-in table of named actions that both the input handler and the on-screen help read. Overrides under `[keys]` in the user config. One prefix, default Ctrl+Space; other keys go to the focused pane; the prefix twice sends it literally.
- **Mouse.** On by default; `mouse_capture = false` turns it off. Click focuses panes, tabs, spaces and agents; drag resizes borders; the wheel scrolls a pane's history; drag selects and copies through the OSC 52 terminal escape; Shift-drag falls through to the terminal. Mouse events are forwarded to programs in panes that request them. Accepted costs: native selection and link clicking need Shift, OSC 52 may be blocked (tmux), and a hard kill can leave mouse reporting on until `reset`.
- **Spaces on one folder** are allowed, with no locking and a visible warning while two overlap.
- **Chat as a pane** (my call): the first pane of the first tab, movable and closable like any other. The alternative is a fixed chat column.
- **Persistence** (my call): server state is in memory; layout is not restored after the server stops in the first version.
- **CLI.** Plain `forge` opens the TUI on the current folder's space. `forge "prompt"` stays headless. Kept: `--version`, `--help`, `update`, `ps`, `attach` (plain line client), `cancel`. Added: `doctor`, `server start|stop|status|reload-config`, `config check|default|reset-keys`, `completion <shell>`.
- **Old code.** The fleet view, the watch pane, their tests and `forge tui` are deleted when the new TUI reaches parity.

## Testing Decisions

- A good test drives external behaviour only: what a client sends to the server and what text and events come back. It does not check the emulator's internals or widget layout.
- **Seam 1, the server's client protocol (highest, most tests).** Start a real server with a fake provider and real PTYs, drive it with a test client, assert on pane screen text, agent events and permission outcomes. This covers spaces, tabs, panes, the pane tools, kind detection, typing priority, controlling-client takeover and lifecycle. The emulator is exercised only through screen reads.
- **Seam 2, the real `forge` binary in a pseudo-terminal (thin).** Only for what the protocol cannot show: key and mouse handling, the prefix key, drawing, terminal restore.
- Prior art: the fake-provider loop tests with event traces, the control-socket tests, the PTY tests, and the pseudo-terminal helper used by the existing TUI tests. Show event traces in test output, since ordering is the thing being taught.

## Out of Scope

- Windows; remote or SSH attach; themes; a plugin API; sharing a session between people.
- Sandboxing shells (still none).
- Blocked-state detection and reading another agent's internal state.
- Restoring layout after the server stops.
- `resume` and `exec`-style commands.

## Further Notes

- Build order, each step its own plan: (1) emulated pane, no UI; (2) server with the space, tab and pane tree and its client protocol; (3) the single-screen TUI client with mouse and prefix keys; (4) agent tools over panes; (5) other agents in panes, kind detection, the agents list, the marker and permission rule, and an optional delegation skill tested with a fake CLI.
- Sources: herdr (`--help` and third-party write-ups, not its source) for workspace, tab, pane and the keymap shape; Codex's TUI notes already in `docs/notes/pty-pane.md`; Matt Pocock's and Superpowers' subagent skills for the files-as-reports pattern.
- Boundaries: the server is a new host for the runtime, not part of it. The runtime stays provider-agnostic and free of CLI code, and no tool call skips validation, permission, execute and record.
