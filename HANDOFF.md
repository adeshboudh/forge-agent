# Handoff: resuming forge-agent on another machine

Written 2026-12-14 at commit `6993f6a` on branch `feat/rust-core`. Delete or rewrite this file when you pick the work up;
it is a snapshot, not documentation. The conversation that produced the code does not travel (Claude Code's memory and
transcripts live under `~/.claude` on the old machine), so this file and `docs/notes/` are the memory.

**Read first, in order:** `AGENTS.md` (what this is, the rules), `CLAUDE.md` (how the assistant must behave: this is a
teaching project, the user's understanding is the deliverable), then this file.

## 1. Set up

```
git fetch origin && git checkout feat/rust-core && git pull
```

- **Needs Linux, WSL or macOS to run the tests.** The control socket is a Unix socket, the PTY tools use a real
  pseudo-terminal, and the CPU/RAM bar reads `/proc`. On Windows use **WSL (Ubuntu) with `build-essential`**; the code
  does not build for native Windows. (The old laptop was Windows 11 driving a WSL Ubuntu toolchain.)
- Rust **1.91 or newer** (`rust-version` in `Cargo.toml`, edition 2024). Install with `rustup`.
- **Build outside `/mnt/c` if you are in WSL:** `export CARGO_TARGET_DIR=$HOME/forge-target`. Building on the Windows
  drive is very slow.
- Check it is healthy:
  ```
  cargo fmt --check
  cargo test            # expect 40 suites, 367 tests, 0 failed
  cargo clippy --all-targets   # expect 0 warnings
  ```
- Line endings: the working copy had CRLF in some files on Windows, with git `autocrlf` warnings ("LF will be replaced by
  CRLF"). They are harmless. `rustfmt` follows the file's existing style.
- Running against a model has **never been done**. Everything is tested with the fake provider, a mock HTTP server and
  real sockets/PTYs. To try a live run: `MODEL_API_KEY=... FORGE_BASE_URL=<openai-compatible url> FORGE_MODEL=<model> cargo run -- "your prompt"`.
  (`OpenAiCompatible::meta` is the only adapter.) Expect to find bugs there.

## 2. What exists

Checkpoints 1 to 4 of `docs/ARCHITECTURE.md` section 22 are done. In commit order since the last push (**all 23 commits
are unpushed until you push**; see the git log):

- **Compaction** (prune tier 1, checkpoint tier 2), **resume** (`--resume`, repairs calls a crash left unanswered),
  `forge ps`, `--detach` workers, `forge attach`, `forge cancel`, the per-session **control socket**.
- **PTY tools** (`pty_start`, `pty_write`, `pty_close`) and the **interactive chat** (`forge` with no prompt).
- **`forge tui`** (ratatui 0.30):
  - fleet view with CPU and RAM in the status bar (Linux only);
  - the detail pane: model, turn, a context gauge with the 75% compaction mark, the latest events;
  - **watch pane** (Enter on a session): follows the log, shows approvals as a dialog (`y` allow, `n` deny, deny is the
    default, and a request too big to read can only be denied), `F4` cancels the session, `q`/Esc/Ctrl-C go back and
    never stop the session;
  - **scrolling** the transcript (Up/Down/PgUp/PgDn/Home/End);
  - **typing to a running session** (`i`, Enter sends, Esc stops typing): the message is queued and read at the start of the
    session's next turn (`docs/notes/steering.md`);
  - **deny with a reason**: with a question open, `i`, type, Enter queues the reason and then denies;
  - **terminals strip** (step 1 of the PTY pane, read only): the session's terminals under the events, Tab cycles, F2
    zooms (`docs/notes/pty-pane.md`).

Every design decision has a note in `docs/notes/` with what real systems do (pi, Codex CLI) and what was rejected. Notes
that matter for what is next: `steering.md`, `pty-pane.md`, `pty.md`, `tui.md`.

### Architecture you must not break (`CLAUDE.md`, "the four boundaries")

1. The CLI is not the agent. 2. The runtime is provider-agnostic. 3. The model never executes anything directly (every
call goes validation, permission, execute, record). 4. Sessions are events (JSONL, one event per line).

Consequences already applied: live terminal output and streaming deltas are **not** events (they are views, not things
that happened), and queued messages are **not** in the log until the model reads them.

## 3. Where to resume

**The next piece is step 2 of the PTY pane: typing into a terminal.** It was blocked on one decision for the user:

> Every *model* `pty_write` asks for approval in work mode, because typing into a program is as powerful as `bash`.
> A person typing is the authority, so it should not ask. But the model and the person would then write into the same
> program with nothing ordering them. **Interleave** (recommended: simple, and a person who types knows they are doing
> it; the pane should say so), or **refuse human input while the model has a `pty_write` pending**?

Ask the user which. The plan once decided:

- `Request::Type { id, text }` on the control socket (one-way, like `Say`), implemented through the `Terminals` trait
  (`src/session/terminals.rs`, implemented by `Ptys` in `src/tools/pty.rs`). It needs a `write` method there that
  goes through the terminal's existing writer, which is already used from `spawn_blocking` because a program that is not
  reading can block a write. Respect `MAX_TYPED_BYTES` (8000).
- In the pane: focus on the strip (a key that does not collide with the message box's `i`; remember that while a
  terminal has focus every plain key belongs to the program, which is why cancel is `F4` and zoom is `F2`).
- Record that a person typed (the session log or a notice), since typed input bypasses the approval the model would face.
  Decide whether that is an event. Do not write the keystrokes themselves into the log without thinking about secrets
  (a password typed into `ssh`).
- Follow the project's turn shape: problem, how real systems do it, our choice and the rejected alternative, code, what
  breaks next. Codex appears to have **no** human stdin (inferred; see `pty-pane.md`), so there is little to copy.

**Other candidates, in rough order of value** (none confirmed with the user):

1. `forge attach` showing terminals (same `Request::Terminals` reads).
2. A chat pane in the TUI (the design artboard "Chat").
3. A live-model smoke test, and fixing what it shows. This is the biggest unknown in the project.
4. `/compact` as a command, and steering for a foreground run or chat (today only `--detach` workers have a socket).
5. **Checkpoint 5** (`AGENTS.md` section 6): OS sandbox, a git worktree per session, `spawn_subagent`.
6. Backlog: native Windows support, a session index instead of re-reading every log each second, line-level scroll
   inside a very tall row, width-aware wrapping (`unicode-width`).

## 4. Known rough edges (all labelled NAIVE in code or notes)

- Queued messages and the control socket exist only for `--detach` workers. A crash loses queued messages (memory only).
- The fleet list re-reads every log in full once a second.
- Terminal output: escape sequences are stripped per read slice, so a sequence cut exactly at a read boundary leaks a few
  characters; terminals run with `TERM=dumb`, so full-screen programs do not work.
- The reason sent with a denial is a separate user message, not attached to the denied call; the model infers the link.
- A test is racy by nature: with the order of "reason, then denial" swapped, `denying_with_a_reason_queues_the_reason_before_the_denial_arrives` fails about two runs in three, not every run.
- CPU and RAM are machine-wide and Linux only.

## 5. Practical tips that cost time on the old machine

- **pty tests read raw bytes, not the screen.** ratatui's frame diff skips unchanged cells, so a needle with a space or a
  hyphen can arrive in pieces. Use short single-word needles (`tests/tui_cli.rs`).
- **Esc followed immediately by another key is read as Alt+key.** In a pty test, sleep between them.
- **WSL occasionally returns `Wsl/Service/0x8007274c` (a connection timeout).** It is transient; retry. Redirect output
  to a file if the tool output comes back empty.
- When editing through a shell, backslash escapes (`\n`) are easy to mangle. Write Rust test code with a file-writing tool
  instead of a quoted shell string.
- Mutation checks are the project's way of proving a test can fail: break the rule, watch a test go red, restore. Keep
  doing that for anything safety-related (approval, sanitizing, ordering).
- The design sample for the TUI (private artifact, may not open on another account):
  https://claude.ai/artifact/UZ8NQGt3d6ArqfUhHo7Wcc (artboards: Fleet, Attach, AttachPty, Chat).

## 6. How the user likes to work

A working Python AI developer, new to Rust. They want each component explained, with the real source of at least two
systems read first, the toy versions labelled, a note written to `docs/notes/`, evidence shown (output, traces), and one
component at a time. They answer with short messages ("next", "go ahead"); when a real decision is theirs, put it to
them in plain terms with a recommendation. Do not push, delete or publish anything without them asking.
