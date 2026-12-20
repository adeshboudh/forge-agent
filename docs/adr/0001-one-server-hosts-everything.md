---
status: parked
---

> **Parked (2026-12-16).** The terminal multiplexer and its server were set aside to focus on the agent and its TUI (`forge tui`). The code is kept at the tag `parked/workspace-tui`. The decision below is not rejected, only not being built: `feat/rust-core` still uses one worker process and socket per session. Reopen it if the workspace work resumes.

# One per-user server hosts every space, shell and agent loop

Shells must outlive the terminal (a dev server the agent started should keep running when the window closes), and the person and the agent must read the same screen. So a single long-lived forge server owns all spaces, PTYs, terminal emulators and agent loops, and the TUI is a client over a socket. This replaces the earlier "no daemon, one worker process and socket per session" design in `src/session/control.rs`; `ps`, `attach` and `cancel` become requests to the server.

## Considered options

- **The TUI process owns everything** (Codex's shape): simplest, but closing the terminal kills every shell and server, and it breaks `--detach`, `ps` and `attach`.
- **A server that owns only shells, with agent loops still in per-session workers:** keeps the old workers, but every pane tool then crosses a second socket, and two processes would own one space.
- **Driving tmux:** gives the agent an exact screen almost free, but the mechanism is tmux's, the chat cannot live inside it, and this repo hand-rolls its mechanisms on purpose.

## Consequences

- One agent loop panicking must not take the shells down: each loop runs as a task behind a catch boundary.
- The server needs a lifecycle (starts on first `forge`, exits when the last space closes) and a protocol for sending screen state to clients.
- Session logs stay JSONL events. Live screen content is state, not events.
