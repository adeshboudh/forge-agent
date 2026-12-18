# Contributing to forge

Thanks for helping. This is a short guide to building forge, running it from source, and getting a
change merged. For what the project is, see the [README](README.md). For how it is put together, see
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

## Run it from source

You need Rust 1.91 or newer. [`mise.toml`](mise.toml) pins it, so `mise install` sets it up; plain
`rustup` works too. Linux, macOS and Windows all build.

```bash
git clone https://github.com/adeshboudh/forge-agent && cd forge-agent
cargo run -- "list the files in this repo"     # one run
cargo run                                       # a chat; type /connect the first time
cargo run -- tui                                # the full-screen view
```

Everything after `--` goes to forge. You need a model key to talk to a real model (`/connect`, or the
provider's environment variable). You do **not** need one to run the tests.

If `cargo build` fails on Windows with the binary in use, a running `forge` is holding
`target\debug\forge.exe`. Build into another folder with `CARGO_TARGET_DIR=<somewhere>`.

## Before you open a pull request

These three must pass. There is no CI workflow for them yet, so run them yourself:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

- `cargo test` takes a few minutes. It needs no network and no key.
- A test named `update_cli` has failed once with "Text file busy" on Linux when run with the rest.
  It is a timing flake. If it is the only failure, run it alone to check.
- Say in the pull request what you ran. "Tests pass" with no command is not evidence.

## How we work

**Slices.** One component at a time, finished and tested, beats several half-built ones. A slice is
not done until it runs and its events show up in the session log.

**The four boundaries.** Breaking one is the main thing review looks for:

1. **The CLI is not the agent.** The runtime emits events; screens and commands only render them.
   No provider calls or tool logic in command handlers.
2. **The runtime is provider-agnostic.** Provider-specific code lives only in `src/providers/`.
   Adding a provider must not touch the runtime.
3. **The model never executes anything directly.** Every tool call goes through registry lookup,
   validation, permission, execution, truncation and recording. Permissions are enforced in code.
   A system prompt is not a security boundary.
4. **Sessions are events, not messages.** JSONL, one event per line.

**Say when it is the simple version.** If you build the naive thing first, leave a comment that
says what a production system does instead and why you deferred it. Silent simplification teaches
the wrong lesson.

**Name your sources.** When a design is modelled on another agent, a paper or a spec, say which.
"Standard practice" is not a source. If you are reasoning from memory, say so. Design write-ups go
in [`docs/notes/`](docs/notes/): what you looked at, where the real systems disagree, what you
picked and what you rejected.

**Use the project's words.** [`GLOSSARY.md`](GLOSSARY.md) defines terms such as session, run, step
and check. Use them, and add a term there when you introduce one.

## Tests

The valuable tests are not UI tests. Drive the agent loop with a **fake provider** that returns
predetermined tool calls, then assert the order of events and the resulting file state. That is
deterministic and costs nothing. Unit-test the pieces that carry safety: path restrictions,
permission decisions, schema validation, provider normalisation, config precedence and session
serialisation.

For a change that fixes a bug, add the test that fails without your fix. For a safety check, show
that the test fails when the check is removed (a quick mutation) before you rely on it.

Tests that touch the user's real keychain or `~/.forge-agent` are not acceptable. Use a temporary
directory and the in-memory secret store (`FORGE_SECRET_STORE=memory`, `MemoryStore`).

## Commits and pull requests

- Commit messages start with a type: `feat:`, `fix:`, `docs:`, `test:`, `refactor:`. Keep the first
  line short and say why in the body when it is not obvious.
- One logical change per commit.
- Open a pull request against `main` and describe what changed, why, and how you checked it.
- If you used an AI assistant, say so, and be ready to explain every line. A patch you cannot
  explain will not be merged.
- Do not commit keys, `.env` files, or session logs. Session logs can contain your prompts and file
  contents.

## Issues

Use GitHub Issues. A good bug report has the forge version (`forge --version`), your OS, the command
you ran, what you expected and what happened. If a run misbehaved, attach the relevant lines of its
session log from `~/.forge-agent/sessions/` after removing anything private.

Labels: `needs-triage` (new), `needs-info` (waiting on the reporter), `ready-for-agent` and
`ready-for-human` (accepted, and who can take it), `wontfix`.

## Security

forge runs commands on your machine, so permission and path bugs matter. If you find a way for the
model, a file it reads or a tool result to run something without the permission check, **do not
open a public issue**. Report it privately through GitHub's "Report a vulnerability" on the
repository's Security tab.

## Benchmarks

To check that a change does not make the agent worse, use the SWE-bench runner in
[`bench/swe/`](bench/swe/). It starts forge once per task inside the task's Docker image, with no
internet except the model API. Setup and rerun steps are in
[`docs/notes/swe-bench.md`](docs/notes/swe-bench.md). Twenty tasks is a small sample: run each build
twice and do not read a one-task difference as an effect.

## License

By contributing you agree that your work is released under the project's MIT license.
