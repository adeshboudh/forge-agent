# Rust migration and background sessions: design

**Date:** 2026-12-12
**Status:** awaiting approval

## Intent

`forge` stays an educational reimplementation of a coding-agent harness. It moves from TypeScript/Node to Rust, keeps the four boundaries, and gains one signature add-on: **background sessions whose state is visible** (running, waiting for approval, finished, failed).

## Goals

- One Cargo package producing a library and the `forge` binary.
- Near-zero CPU while idle and bounded memory in long-running sessions.
- A narrow read-only loop first, proven by deterministic tests with no network.
- Docs with no stale TypeScript, Node or `.docx` references.

## Non-goals

- A daemon, a TUI, provider switching, memory, sandboxing or worktrees in the early slices.
- Persisting sessions across machine reboots as *running* processes. A rebooted session shows as `interrupted` and can later be resumed.

## Anti-goals

- A port that compiles but weakens a boundary (validation, path containment, permission before execution).
- Large unexplained code drops. The owner must be able to explain each part.

## Constraints

- The four boundaries in `AGENTS.md` §4 are unchanged.
- The agent loop, tool dispatch and permission engine are written by hand.
- Toolchain: Rust stable, pinned through `mise.toml` (installed: 1.100.1).

## Approaches: background sessions

| | How | Cost |
|---|---|---|
| **A. One detached process per session (chosen)** | State is derived from the session's JSONL log plus a lock file | No daemon, near-zero idle cost. Approving from another terminal needs a small per-session socket |
| B. `forged` daemon | One supervisor owns all sessions | Easier control, but needs its own lifecycle and protocol, and one crash affects every session |
| C. tmux wraps each session | tmux keeps processes alive | Least code, but an external dependency, and the log is still needed for state |

The owner picked A. tmux can be added later as an optional viewer. `portable-pty` does not keep sessions alive; it is only needed if `bash` must give a child a terminal.

## Design

### Layout

```
Cargo.toml
src/lib.rs
src/main.rs          # clap; renders events; no agent logic
src/agent/           # events.rs, runtime.rs, context.rs
src/providers/       # provider.rs, fake.rs
src/tools/           # tool.rs, registry.rs, dispatcher.rs, read_file.rs
src/security/        # paths.rs, permissions.rs
src/session/         # store.rs, state.rs
tests/               # loop, tool, path, store tests
```

A single package rather than a workspace: module boundaries are enough now, and a split is mechanical later.

### Runtime rules

- `tokio` current-thread runtime. No polling loops; waiting is always an await on a channel, socket, child process or file notification.
- Cancellation uses `CancellationToken`, checked with `select!`.
- Channels are bounded. The loop writes a durable event to the store **before** sending it to the renderer. A slow renderer may lose live deltas, never durable events.
- Blocking or CPU-heavy work (file scans, search) goes to `spawn_blocking`.
- Tool output and scrollback are capped.

### Events

A `serde`-tagged enum with the same wire names as today (`run.start`, `tool.call`, ...) and the same envelope (`seq`, `ts`, `turn`). Durability is decided by an exhaustive `match`, so a new variant cannot be forgotten.

### Tools

- A typed trait with `serde` arguments and a `schemars`-generated schema, erased behind one object-safe trait for the registry.
- The erased trait splits **prepare** (parse and validate) from **execute**. This lets permission be decided between the two, which `ARCHITECTURE.md` §8.2 requires and the current TypeScript cannot do.
- Numeric limits are enforced in code or in the argument types. A `schemars` range attribute only describes a limit to the model; it does not check it.
- Every `tool.call` gets a `tool.result`, including on unknown tool, invalid arguments, denial and cancellation.

### Path containment

Ported with its tests, plus one fix. **The current code has an escape:** a dangling symlink inside the workspace that points outside is accepted, because the missing target makes resolution fall back to the parent and re-attach the link name. A later write through it lands outside the workspace. Confirmed by a probe on 2026-12-12. The Rust version resolves symlinks component by component and rejects this case, with a regression test.

Deferred and labelled in code: the race between checking a path and opening it.

### `read_file`

Same behaviour and messages, but it streams the file and keeps only the requested window, so a huge file does not load into memory. Truncation cuts on a UTF-8 character boundary.

### Provider

`LLMProvider` takes a normalized request and a cancellation token. The flat message shape is kept and stays labelled as the naive version. The fake provider records requests and replays a script, and fails loudly when the script runs out.

### Loop

Build context, call the provider, record, dispatch each call, append results, repeat. Stops on: final answer, cancellation, 30 turns, 100 tool calls, unrecoverable error. Token and cost budgets are deferred. In slice 1 the permission engine allows read-only tools and denies everything else.

### Session store and state

One JSONL file per session under `~/.forge-agent/sessions/`, one writer, one line per event. A torn final line from a crash is ignored; a bad line elsewhere is an error.

State is computed from the log and the lock, never stored separately:

| State | Condition |
|---|---|
| `running` | lock held, no unanswered `approval.required` |
| `waiting_approval` | lock held, unanswered `approval.required` |
| `completed` | `run.end` with `final_response` |
| `cancelled` | `run.end` with `cancelled` |
| `failed` | `run.end` with any other reason |
| `interrupted` | no `run.end` and lock free |

The lock is what stops a crashed process from showing as `running` forever.

## Phases

1. **Slice 1**, delivered in five explained steps: crate and events; tool contract, paths and `read_file`; provider and fake; dispatcher and loop; session store, state and loop tests. The binary parses its arguments and says plainly that no real provider exists yet.
2. **Read-only agent:** OpenAI-compatible adapter (`reqwest`), `list_directory`, `grep`, `find_files`, CLI rendering.
3. **Mutations:** `edit_file`, `write_file`, `bash`, permission modes and approvals, then detach, `forge ps`, `forge attach`, per-session socket.
4. **Later:** resume, compaction, fleet view (`ratatui`). Provider switching, memory and stricter sandboxing remain separate modules.

Phases 1 and 2 together are Milestone A.

## Slice 1 tests

Existing TypeScript cases are ported. New loop tests assert exact event order for: a normal run, unknown tool, invalid arguments, denied tool, turn and tool-call caps, provider error, cancellation mid-batch, and a log that reads back equal to the durable events emitted.

## File changes

- **Rewrite:** `docs/ARCHITECTURE.md`, `docs/notes/stack.md`, commands and status in `AGENTS.md`, teaching anchors in `CLAUDE.md` (Rust explained for a Python developer), `docs/notes/roadmap.md` where it cites the spec.
- **Add:** `README.md`, `Cargo.toml`, `src/**.rs`, `tests/**.rs`, `target/` in `.gitignore`.
- **Delete, after the matching Rust tests pass:** `src/**/*.ts`, `tests/**/*.ts`, `package.json`, `pnpm-lock.yaml`, `tsconfig.json`, `node_modules/`.
- **Untouched:** `.idea/`, file mode changes, `docs/notes/source-video.md` (historical).

Nothing is committed unless the owner asks.

## Left to the builder

Exact type names, the async trait mechanism, error type layout, and crate choices for file locking and timestamps.
