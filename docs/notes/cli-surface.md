# CLI surface: doctor, config, completion, server reload-config (ticket #12)

## Problem

`forge` was missing the standard CLI surface every other tool has: a way to
validate the config (`config check`), see the defaults (`config default`),
recover from a bad keymap (`config reset-keys`), install shell completions
(`completion`), diagnose a broken setup in one command (`doctor`), and make
a running server pick up a fixed config without a restart (`server
reload-config`). The config file itself was also a merge hazard: tickets #9
(`mouse_capture`) and #10 (`[agents]`) land keys in the same `config.toml`
in parallel, so a strict validator written today would start failing on
their keys tomorrow.

## What other systems do

I did not read external implementations for this slice: the surface is
small, and the repo already contained the patterns that decide it. What I
actually read:

- `src/workspace_keys.rs`: the `[keys]` loader, whose file:line errors the
  ticket requires `config check` to reuse (so there is exactly one parser
  for that table).
- `src/update.rs`: the release lookup (`FORGE_UPDATE_URL` override for
  tests) and the `is_newer` comparison, both reused by `doctor`'s version
  check instead of reimplemented.
- `src/server.rs` (plus `tests/server.rs`, `tests/server_cli.rs`): the
  additive JSON protocol (`Request`/`Reply`), which is why `ReloadConfig`
  is a new request variant and nothing else changes.
- `tests/update_cli.rs` and `tests/support`: the mock-release and mock-HTTP
  pattern the `doctor` and `config` integration tests copy.

From general knowledge (not verified against source for this ticket):
Homebrew's `brew doctor` prints per-check pass/warn/fail lines where
warnings never fail the run, and `rustup`/`cargo` generate completions from
the real CLI definition rather than hand-writing scripts. Both shaped the
output format and the `clap_complete` choice below.

## Our choice

- **One known-keys list in `src/config_cmd.rs`** (`KNOWN_SECTIONS`,
  `KNOWN_TOP_KEYS`), extended in one line. The `[keys]` table is delegated
  to `workspace_keys::load_keymap` untouched; everything else is a
  line-based structural scan. Unknown top-level keys/sections are warnings
  carrying the key name, never errors.
- **`doctor` as a binary module** (`src/doctor.rs`), because it reuses the
  binary-only `update` helpers. The shared config logic lives in the lib
  (`forge::config_cmd`) so the server can reuse it for reloads.
- **Network behind a small `Net` trait** (`probe` + `latest`), with pure
  `assess_*` functions mapping fabricated inputs to pass/warn/fail. Unit
  tests cover the mapping; the real binary is tested with temp HOME/state
  dir and local mock servers.
- **Completion via `clap_complete`** (the one permitted new dependency),
  generated from the real `Cli`, with our own `CompletionShell` enum pinned
  to exactly bash/zsh/fish.
- **`ReloadConfig` as an additive protocol request.** The server re-reads
  and re-validates the file; warnings do not fail a reload, an invalid
  entry fails naming file, line and key. The server owns no config-driven
  state yet, so "applies" currently means "the next reader sees valid
  config without a restart".

## Rejected alternative

- A strict `config check` that errors on unknown keys (like the `[keys]`
  loader errors on unknown actions). Rejected: it would turn tickets #9
  and #10 landing into breaking changes for `check` and `doctor`.
- Hand-written completion scripts. Rejected: they rot when subcommands
  change; generating from `Cli` cannot disagree with the binary.
- A `doctor` that probes the network inline. Rejected: untestable without
  the network; the trait keeps every verdict a pure function of injected
  inputs.

## What breaks next

- `config_cmd::check` is line-based (no multi-line strings, one
  `name = value` per line). If a ticket needs richer TOML, replace the
  scan with a real parser — the warning-vs-error contract stays.
- `ReloadConfig` validates only; tickets #9/#10 should hang their state
  off it (the `State.dir` field and the dispatch arm are the hooks).
- The reachability probe is `GET {base}/models`; providers whose cheap
  endpoint differs need a per-provider probe path.
- `doctor`'s terminal guesses (mouse "likely", OSC 52 "likely supported")
  are heuristics, and `version` never fails — an offline machine reports
  warnings, not errors, by design.
