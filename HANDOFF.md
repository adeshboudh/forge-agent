# Handoff: resuming forge-agent on another machine

Written 2026-12-14 at commit `6993f6a`, updated 2026-12-15 for the typing step on branch `feat/rust-core`. Delete or rewrite this file when you pick the work up;
it is a snapshot, not documentation.

> **Superseded since this was written (2026-12-20):** the PTY tools, the terminals strip (F2/F3, Tab) and the `tests/pty.rs`
> tests were removed (`docs/notes/pty-pane.md`). Bare `forge` now opens the full-screen interface; the line chat is
> `forge --plain`. Sessions have names and `forge rename`; plugins and skills have `forge plugin` / `forge skill`; there are
> more install channels. The live reference is `docs/COMMANDS.md` and `docs/notes/distribution.md`. Where a line below
> disagrees, those and the code win. The conversation that produced the code does not travel (Claude Code's memory and
transcripts live under `~/.claude` on the old machine), so this file and `docs/notes/` are the memory.

**Read first, in order:** `AGENTS.md` (what this is, the rules), `CLAUDE.md` (how the assistant must behave: this is a
teaching project, the user's understanding is the deliverable), then this file.

## Latest session (2026-12-17 to 18): read this first

Branch `feat/rust-core`. Remote is called `github` here (`git push github feat/rust-core`).

**Done and committed**
- Model picker (`src/tui/accounts.rs`): models.dev `status: "deprecated"` is kept in the price cache and marked; a model
  verified earlier that the provider's `/models` no longer returns is removed from `selection.json` and the picker (with a
  notice; never when the list failed to load); order is verified-here, then A to Z, deprecated last.
- Chat `/help` lists commands A to Z (the TUI popup already did).
- **Keys are no longer in a plaintext file by default.** `src/providers/secret_store.rs` (`SecretStore`, OS keychain via the
  `keyring` crate, in-memory, and the old file as an opt-in) and `src/providers/vault.rs` (one entry per provider +
  `connected.json` of names, and `migrate_legacy_file`, which deletes `credentials.json` only after every key reads back
  equal). `FORGE_SECRET_STORE=file|memory` overrides; anything else is the OS store. Notes: `docs/notes/keyring.md`.
- `src/detach.rs`: if the running binary was replaced (cargo rebuild, `forge update`), starting a session says
  "forge was updated or rebuilt while it was running... Quit and start forge again" instead of `No such file or directory`.

**In progress: TUI refactor from the Stitch mocks.** Mocks are in `docs/design/stitch_modern_terminal_dashboard_ui.zip`
(design system + 7 HTML screens; read them as data). Gap analysis and order: `docs/notes/tui-refactor.md`. The palette
already matches `src/tui/watch.rs`; the work is layout and information.
- Slice 1 done (watching-session screen): tool calls drawn as a tree (`├─`/`╰─`), tool-name column, right-aligned result
  summary (`✓ 4 matches`, `✓ 212 lines`, `+a −d`, `allowed by you`). Code: `tool_line`, `summary`, `target_kind` in
  `src/tui/watch.rs`.
- Next, in order: slice 2 the command-output block (bash output in a raised block under its row); slice 3 header (turn,
  tokens, `model · mode`, status pill); slice 4 prompt bubble with inline highlighting and the `send` chip. Then approval + diff,
  start screen, animations. The subagents screen waits for the launcher (only profile loading exists, `docs/notes/subagents.md`).
- `summary()` parses the text each tool writes for the model: NAIVE, labelled in the code. The structured fix is for the tool
  to return the count.

**Not done / not checked (be honest about these)**
- Never run on Windows: the keychain store (Credential Manager), the migration, the new TUI rows.
- The first-run migration was only tested with temp dirs and fakes. The author's real `~/.forge-agent/credentials.json` has
  not been migrated; it happens on the next `forge` or `forge tui` start (a message says so). If the keychain is
  unreachable, it warns and leaves the file; `FORGE_SECRET_STORE=file` keeps using the file.
- Unchecked: whether the bash tool strips provider key variables from child environments (a model running `env` might see an
  exported key).
- Next planned step for keys: step 3, a single `settings.json` (selected model + connected providers) replacing
  `selection.json` and `connected.json`; `verified` stays a cache. Then the sub-agent launcher on top of it.
- No warning at session start when the model in use is deprecated or gone; only the picker shows it.
- `tests/pty.rs::the_model_and_a_person_can_both_type_and_neither_line_is_torn` failed once under full parallel load and
  passes alone (3 of 3). A timing flake, not caused by these changes.
- SWE-bench / Terminal-Bench: not started here; the user runs it on the Windows PC (roadmap section 1 recommends a small fixture
  repo first). Linux box had 85 GB free; the full Terminal-Bench 2 image set is about 71 GB compressed.

**Working agreement reminder:** `CLAUDE.md` applies: explain, then write; one component at a time; label NAIVE versions.

## 0. Brand

The identity is in `docs/brand/` (read `BRAND.md`): a prompt chevron, a spark and an ingot cursor; the mascot is **Spark**.
In code it is `src/brand.rs`: Spark's four moods (ready, working, asking, failed) as header glyphs, and a plain-ASCII twin
of every mark because the stars are Unicode, not ASCII. `FORGE_ASCII=1` forces ASCII, `=0` forces Unicode; otherwise it is
guessed from `TERM`, the locale and, on Windows, whether the terminal is a modern one. The guess is NAIVE (env vars, not a
terminal query). Applied: the `forge tui` watch header and home screen, the installers, the README. Not yet: `forge --version`.

## 1. Set up

```
git fetch origin && git checkout feat/rust-core && git pull
```

- **Runs natively on Linux, macOS and Windows** (Windows added on `feat/windows`). Everything that differs between them
  is in two places: `src/platform.rs` (private files, killing a command's whole process tree with a job object, which
  shell to use, terminal echo, paths shown to the model with `/`) and `src/session/ipc.rs` (a Unix socket on Unix, a
  named pipe on Windows). Read those first.
  - **Shell on Windows:** Git Bash if Git for Windows is installed (found from `git.exe` on PATH, then the usual install
    folders; never `System32\bash.exe`, which is WSL), else PowerShell. The `bash` tool's description tells the model
    which one it got.
  - **Not done on Windows (NAIVE, labelled in code):** the PTY tools build (ConPTY) but are untested there
    (`tests/pty.rs` is Unix only); the pty-driven CLI tests (`tui_cli`, `chat_cli`, `connect_cli`) and `update_cli` are
    Unix only; files are private only through the profile folder's inherited ACL (no explicit ACL); the control pipe's
    default ACL lets other local users read it; the CPU/RAM bar has real readings on Linux and Windows, none on macOS; a command is in its job
    object a moment after it starts. `install.ps1` and `forge update` were checked by hand against a local release, not in
    CI. Windows binaries are not code-signed.
  - **Test environment on Windows:** tests that clear the environment must pass `support::os_basics()` (SystemRoot, PATH),
    or sockets and the shell fail.
  - Needs a Windows terminal run by hand for: raw-mode chat, key entry with echo off (`/connect`), and `forge tui`.
- On Linux or macOS the toolchain needs `build-essential`. On Windows you can still build in WSL (Ubuntu) if you prefer;
  both work.
- Rust **1.91 or newer** (`rust-version` in `Cargo.toml`, edition 2024). Install with `rustup`.
- **Build outside `/mnt/c` if you are in WSL:** `export CARGO_TARGET_DIR=$HOME/forge-target`. Building on the Windows
  drive is very slow.
- Check it is healthy:
  ```
  cargo fmt --check
  cargo test            # expect 46 suites, 460 tests, 0 failed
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
- ~~**PTY tools**~~ (removed later) and the **interactive chat** (then `forge` with no prompt; now `forge --plain`).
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
  - ~~**terminals strip**~~ (removed later; `docs/notes/pty-pane.md` records why).

Every design decision has a note in `docs/notes/` with what real systems do (pi, Codex CLI) and what was rejected. Notes
that matter for what is next: `steering.md`, `pty-pane.md`, `pty.md`, `tui.md`.

### Architecture you must not break (`CLAUDE.md`, "the four boundaries")

1. The CLI is not the agent. 2. The runtime is provider-agnostic. 3. The model never executes anything directly (every
call goes validation, permission, execute, record). 4. Sessions are events (JSONL, one event per line).

Consequences already applied: live terminal output and streaming deltas are **not** events (they are views, not things
that happened), and queued messages are **not** in the log until the model reads them.

## 3. Where to resume

**Step 2 of the PTY pane (typing into a terminal) is done.** The open question was settled with interleaving: a
person's typing needs no approval and lands between the model's writes (`pty-pane.md`, "As built (step 2)"). The pane
types a line at a time with F3. The honest gaps are the line mode (no per-key typing), and that nothing in the log
records that a person typed (see the note for why).

**Next, nothing is chosen yet; ask the user.** The natural follow-ons to the terminals work:

- A content-free "a person typed into pty N" event (needs a path from the socket to the loop, like the inbox).
- Per-key typing over a persistent ordered stream, if full-screen programs are ever wanted (also needs a real `TERM`
  and a terminal emulator such as `vt100`; today terminals run with `TERM=dumb`).

**Other candidates, in rough order of value** (none confirmed with the user):

1. `forge attach` showing and typing to terminals (same `Request::Terminals` / `Type`).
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

## Providers and `/connect` (added 2026-12-15, after the PTY steps)

Read `docs/notes/providers.md`. In short: `forge` (it opens the screen), then `/connect` (or `/login`) picks a provider from a small
catalog, takes the key with terminal echo off, lists the models, **probes the chosen model with a real tool call**
(`qualify`), and only then stores the key (`~/.forge-agent/credentials.json`, 0600) and selects the model
(`selection.json`). `/logout` removes it. A new session starts with what was selected; the env var still wins over the stored key.

The first thing to do on the other laptop: **try it against a real provider.** Nothing in this area has touched one. The
catalog's base URLs are recalled from memory and unverified; a wrong one shows up as a failed model list or probe. Fix it in
`src/providers/catalog.rs`.
