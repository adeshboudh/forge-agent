<p align="center"><img src="docs/brand/lockup.svg" alt="forge" width="360"></p>


A coding agent for your terminal, written in Rust. It explores your code, edits it, runs commands and tests, and asks before anything that changes your machine.

## Install

Linux or macOS. This downloads a prebuilt binary from the latest GitHub release, checks its sha256, and puts `forge` in `~/.local/bin`:

```bash
curl -fsSL https://raw.githubusercontent.com/adeshboudh/forge-agent/main/scripts/install.sh | sh
```

Windows (PowerShell). The same, into `%LOCALAPPDATA%\Programs\forge`, which it adds to your user PATH:

```powershell
irm https://raw.githubusercontent.com/adeshboudh/forge-agent/main/scripts/install.ps1 | iex
```

On Windows the agent's shell commands run in Git Bash if Git for Windows is installed, and in PowerShell otherwise, and the model is told which.

To update later, run `forge update`. It checks for a newer release and replaces the installed binary (it leaves a cargo-installed or development build alone and says so).

Read the script before piping it to a shell. The checksum catches a corrupted download, not a compromised release. Or build it yourself: `cargo install --git https://github.com/adeshboudh/forge-agent`.

## Use

```bash
forge                               # start a chat
forge "read Cargo.toml and explain what this project does"
```

The first time, run `forge` with no prompt and type `/connect`. Pick a provider, paste its key (it is not shown), and choose a model. forge checks that the model can drive the agent before saving anything. `/logout` forgets a stored key.

Chat commands: `/help`, `/connect` (alias `/login`), `/logout`, `/exit`. Ctrl-C stops the current run; Ctrl-D leaves.

A key set in the provider's environment variable is used in preference to a stored one. Stored keys live in your operating system's secret store (Windows Credential Manager, or GNOME Keyring / KWallet on Linux), not in a file; the first run after updating moves any keys from the old `~/.forge-agent/credentials.json` and deletes it. On a machine with no secret store, `FORGE_SECRET_STORE=file` keeps keys in that file instead (readable by you only). Sessions are logged to `~/.forge-agent/sessions/`.

`--model` or `FORGE_MODEL` override the chosen model for one run. `FORGE_BASE_URL` points forge at a different server.

## What it can do

Tools: `list_directory`, `find_files`, `grep`, `read_file`, `edit_file`, `write_file`, `bash`, long-running terminals, and a TODO list. It loads `AGENTS.md` from the current directory and offers skills from `.forge-agent/skills/` (in the project or your home directory). Replies stream when the output is a terminal.

Permissions: changes and commands ask first. `--mode plan` forbids changes; `--mode full` skips the question. `--detach` runs a session in the background; `forge tui` asks what to do, runs the agent and lets you watch and steer it (`forge tui --session <id>` reopens one; `forge ps` lists sessions).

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
