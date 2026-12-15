# forge

A coding agent for your terminal, written in Rust. It explores your code, edits it, runs commands and tests, and asks before anything that changes your machine.

## Install

Linux or macOS (Windows: use WSL). This downloads a prebuilt binary from the latest GitHub release, checks its sha256, and puts `forge` in `~/.local/bin`:

```bash
curl -fsSL https://raw.githubusercontent.com/adeshboudh/forge-agent/main/scripts/install.sh | sh
```

To update later, run `forge update`. It checks for a newer release and replaces the installed binary (it leaves a cargo-installed or development build alone and says so).

Read the script before piping it to a shell. The checksum catches a corrupted download, not a compromised release. Or build it yourself: `cargo install --git https://github.com/adeshboudh/forge-agent`.

## Use

```bash
forge                               # open the workspace for this folder
forge "read Cargo.toml and explain what this project does"
forge ps                            # list sessions and what each is doing
forge attach <id>                   # watch a session, answer its approvals
forge cancel <id>                   # stop a running session
forge server start|stop|status      # manage the per-user server
forge doctor                        # diagnose config, server, credentials
forge config check|default|reset-keys
```

Plain `forge` opens the single-screen workspace: spaces, tabs and panes, with
the chat as a pane. `forge "prompt"` stays headless and prints events, so
scripts and tests keep working. `forge attach` is the plain line-based client
for watching a session from another terminal.

The first time, run `forge` and type `/connect` in the chat pane. Pick a provider, paste its key (it is not shown), and choose a model. forge checks that the model can drive the agent before saving anything. `/logout` forgets a stored key.

Chat commands: `/help`, `/connect` (alias `/login`), `/logout`, `/exit`. Ctrl-C stops the current run; Ctrl-D leaves.

A key set in the provider's environment variable is used in preference to a stored one. Stored keys live in `~/.forge-agent/credentials.json`, readable by you only. Sessions are logged to `~/.forge-agent/sessions/`.

`--model` or `FORGE_MODEL` override the chosen model for one run. `FORGE_BASE_URL` points forge at a different server.

## What it can do

Tools: `list_directory`, `find_files`, `grep`, `read_file`, `edit_file`, `write_file`, `bash`, pane tools for long-running programs, and a TODO list. It loads `AGENTS.md` from the current directory and offers skills from `.forge-agent/skills/` (in the project or your home directory). Replies stream when the output is a terminal.

Permissions: changes and commands ask first. `--mode plan` forbids changes; `--mode full` skips the question. `--detach` runs a session in the background; `forge ps` lists sessions and `forge attach` watches one.

## Know before you run it

- There is no sandbox yet. An approved command can do anything you can.
- `read_file` contents are sent to the model. Files that look like secrets by name (`.env`, `*.pem`, `*.key`, SSH keys and similar) are refused, but a secret inside any other file is not detected.
- Check your provider's terms for how it uses your prompts and files. Some discounted models are offered in exchange for training on them; forge tells you when it knows a model is one.

## Develop

Linux or macOS. Rust is pinned in `mise.toml`.

```bash
mise install
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Design: [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md). Contributor rules: [`AGENTS.md`](AGENTS.md). Design notes: [`docs/notes/`](docs/notes/). Releases are built by `.github/workflows/release.yml` when a `v*` tag is pushed.

## License

MIT
