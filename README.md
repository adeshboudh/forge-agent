# forge

An educational reimplementation of a production coding-agent harness, in Rust. The aim is to understand the loop, the tool layer, the permission boundary and the session model by building them.

## Status

Milestone A in progress. The agent loop, `read_file`, permissions and the JSONL session store are built and tested against a scripted provider. **There is no real model adapter yet, so `forge` cannot run a task.**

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
