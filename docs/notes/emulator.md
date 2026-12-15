# Which terminal emulator crate (ticket #2)

Read 2026-12-15 from the crate sources in `~/.cargo/registry` (vt100 0.18.1, alacritty_terminal 0.26.0) and `cargo info`.
Not run yet: nothing here is benchmarked or tried against a real program.

## The problem

A pane's shell writes a byte stream full of escape sequences (move cursor, clear line, switch to the alternate
screen). "What is on screen" is only defined after something interprets that stream. Today our terminals avoid the
question: `TERM=dumb`, `NO_COLOR=1`, so the bytes are already plain text (`docs/notes/pty-pane.md`). A shell a person
uses, and vim or htop, need a real interpreter, and the person and the agent must read the *same* result.

## The two candidates

| | `vt100` 0.18.1 | `alacritty_terminal` 0.26.0 |
|---|---|---|
| What it is | Parser plus screen state, "the parser component of a terminal emulator pulled out", written for programs like `screen` and `tmux` | The core of the Alacritty terminal emulator |
| Size (src) | about 5.1k lines | about 11.7k lines |
| MSRV | 1.85 (we pin 1.91) | 1.85 |
| Plain text of the screen | `Screen::contents()`, per-row `rows()`, `contents_between()` | walk the grid cell by cell yourself |
| Cursor | `cursor_position()` | in the grid / renderable content |
| Scrollback | `scrollback_len()`, `set_scrollback(n)` | grid history |
| Send a screen to another process | `contents_formatted()`, `contents_diff(prev)`, `state_diff(prev)` return escape strings that rebuild or update a screen | damage tracking for a renderer; no ready-made "serialise for a client" |
| Mouse mode a program asked for | `mouse_protocol_mode()`, `mouse_protocol_encoding()` | mode flags on the term |
| Selection, search, vi mode | none | yes (`selection`, `search`, `vi_mode`) |
| Brings its own PTY and event loop | no (you feed it bytes) | yes (`tty`, `event_loop`), optional to use |

## What other systems chose

- **herdr** (the published `herdr` 0.1.0 crate's `Cargo.toml.orig`, an early version, so not proof of today): `vt100` 0.16,
  `portable-pty` 0.9, `ratatui` 0.30, `tui-term` 0.3, `crossterm`. Same PTY crate and ratatui version as ours.
- **Codex CLI**: no emulator seen; plain-text tails (`pty-pane.md`).
- Not read: tmux, zellij, wezterm, Claude Code. Do not cite them from memory.

## Where the choice bites

1. **The agent reads text, the client needs a picture.** `vt100` gives both from one object: `contents()` for the
   model, `contents_formatted()` / `contents_diff()` for a client. That is our "one grid, two readers" rule in the spec.
2. **Selection and search** (mouse ticket #9) are free in alacritty_terminal and ours to write with vt100. We would
   only need rectangular text selection, which `contents_between()` already covers.
3. **Weight.** alacritty_terminal pulls `polling`, `rustix`, `regex-automata`, `parking_lot` and its own PTY layer
   beside our `portable-pty`. Two PTY stacks in one binary is the real cost.

## Decision (2026-12-15)

`vt100` 0.18.1. One object gives the model its text (`contents()`) and, later, a client its picture
(`contents_diff()`). Rejected: `alacritty_terminal`, for a second PTY stack beside `portable-pty` and features
(selection, search) we do not need yet. The cost we accepted: we write mouse selection ourselves in ticket #9.
