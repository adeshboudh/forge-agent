# Stack decisions

What we picked, what we rejected, and why. Written for a Python developer.

## Quick mapping

| Rust | Python | Notes |
|---|---|---|
| `cargo` | `uv` | builds, deps, tests |
| `Cargo.toml` / `Cargo.lock` | `pyproject.toml` / `uv.lock` | |
| `cargo check`, `clippy` | `mypy`, `ruff` | checking is part of every build |
| `serde` + `schemars` | Pydantic | parsing and JSON Schema |
| `cargo test` | `pytest` | built in |
| `tokio` | `asyncio` | the runtime is a library you choose |
| `spawn_blocking` | `asyncio.to_thread` | |
| trait | `typing.Protocol` | implemented explicitly, not by shape |
| `ignore`, `globset` | ripgrep's walker and glob matching: `.gitignore` rules are not a core concept worth rewriting |
| `regex` | search that cannot backtrack forever |
| `rustix` | process-group kill and the non-dumpable flag without writing `unsafe` |
| `reqwest` | HTTPS to the model provider |
| `clap` | `argparse` / Typer | |
| `tracing` | `logging` / structlog | |

## Language: Rust

Changed on 2026-12-12 from TypeScript, which the first five modules were written in.

The owner's reasons: a single `forge` binary, low idle CPU and memory, and a fit with long-running background sessions.

What it costs: a steeper language to learn alongside the agent concepts, slower iteration, and two of the reference harnesses (pi, Gemini CLI) are no longer in our language. Codex CLI is Rust.

## Async runtime: tokio, current-thread

The work is waiting on a model, a child process or a user. One thread is enough, and blocking work goes to `spawn_blocking`. Rejected: the multi-thread runtime (idle threads we do not need).

## Provider calls: raw HTTP, no SDK

An SDK hides what this project exists to learn: how tool calls are encoded, how deltas arrive, how usage is reported. The cost is writing our own retry and error handling. HTTP goes through `reqwest` with `rustls`.

## Dependencies

| Crate | Why |
|---|---|
| `tokio`, `tokio-util` | runtime, channels, `CancellationToken` |
| `serde`, `serde_json` | events, tool arguments, JSONL |
| `schemars` | JSON Schema generated from argument types |
| `serde_path_to_error` | names the bad field in an error the model reads |
| `jiff` | RFC 3339 timestamps |
| `clap` | argument parsing |
| `tracing`, `tracing-subscriber` | diagnostics |
| `tempfile` (tests) | throwaway directories |

`portable-pty` (PTY tools), `ratatui` (the terminal view; its CPU and RAM figures are read from `/proc` by hand, see `notes/tui.md`).

The rule: no library may make a core concept disappear. The agent loop, tool dispatch and permission engine are written by hand (`AGENTS.md` §2).

File locking uses `std::fs::File::try_lock`, so no crate.

## Platforms

Linux and macOS. The session store and tests use Unix permissions and symlinks. Windows is open (`ARCHITECTURE.md` §24).
