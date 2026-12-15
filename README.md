# forge

An educational reimplementation of a production coding-agent harness, in Rust. The aim is to understand the loop, the tool layer, the permission boundary and the session model by building them.

## Status

Checkpoint 3 is complete. `forge` can answer a prompt by exploring, changing and testing your code through Meta's Model API. Its tools are `list_directory`, `find_files`, `grep` and `read_file`, plus `edit_file`, `write_file` and `bash`. There is no sandbox yet, so every command asks, and an approved command can do anything you can. Changes ask before happening (`--mode plan` forbids changes, `--mode full` skips the question). It loads `AGENTS.md` from the current directory, keeps a TODO list, and offers skills from `.forge-agent/skills/` (in the project or your home directory). The adapter is tested against a local mock server and has been checked against the live API. Replies stream when the output is a terminal.

## Install

Linux or macOS (Windows: use WSL). This downloads a prebuilt binary from the latest GitHub release, checks its sha256, and puts `forge` in `~/.local/bin`:

```bash
curl -fsSL https://raw.githubusercontent.com/adeshboudh/forge-agent/main/scripts/install.sh | sh
forge            # then type /connect to add a provider key
```

Read the script before piping it to a shell. The checksum catches a corrupted download, not a compromised release. Or build it yourself: `cargo install --git https://github.com/adeshboudh/forge-agent`. Releases are built by `.github/workflows/release.yml` when a `v*` tag is pushed.

## Run

```bash
export MODEL_API_KEY=...            # from the Meta Model API dashboard; forge does not read .env itself
cargo run -- "read Cargo.toml and explain what this project does"
```

> **Data terms.** The default model, `muse-spark-1.3-contributor`, is discounted in exchange for [permission to train future Meta models](https://dev.meta.ai/docs/pricing-rate-limits) on your prompts, code, files and replies. For work that must not be shared, use `--model muse-spark-1.3` or set `FORGE_MODEL`.
>
> `read_file` contents are sent to the model. Files that look like secrets by name (`.env`, `*.pem`, `*.key`, SSH keys and similar) are refused, but a secret inside any other file is not detected.

`FORGE_BASE_URL` points the adapter at another OpenAI-compatible server. `MODEL_API_KEY` is sent to whatever it names. Sessions are logged to `~/.forge-agent/sessions/`.

## Develop

Linux or macOS. Rust is pinned in `mise.toml`.

```bash
mise install
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## Read next

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md): the spec
- [`AGENTS.md`](AGENTS.md): rules, study corpus, conventions
- [`docs/notes/`](docs/notes/): how other harnesses solve each piece, and what we chose

## License

MIT
