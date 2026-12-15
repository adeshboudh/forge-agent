# Providers: catalog, key store, qualification

Status: three pieces built (`src/providers/{catalog,credentials,qualify}.rs`). `forge login`, the config that records the
chosen provider and model, and wiring into `main.rs` are **not built**. Nothing here has run against a live server.

## The three pieces

- **`catalog`**: data. Provider id, name, base URL, the env var that overrides a stored key, a default model only where we
  already know one (Meta). Every entry speaks the OpenAI-style Chat Completions protocol, so one adapter serves them all.
  Anthropic's and Gemini's native APIs need their own adapter first and are not listed.
- **`credentials`**: `~/.forge-agent/credentials.json`, mode 0600 in a 0700 directory. Env var beats the file (spec §17).
- **`qualify`**: asks a model to call a tool and to answer after the result. The only real evidence that a model fits.

## Decisions

- **No model list in the catalog.** I first proposed an allowlist of verified models with context sizes. I cannot verify
  current ids or windows from here, and a wrong entry reads as knowledge. Instead `qualify` runs at login and the models
  that pass are remembered on the machine. Rejected: a shipped list (goes stale silently).
- **Key file, not keychain.** NAIVE. Production uses the OS keychain. I have not read Codex's or Claude Code's source on this
  (recalled only), so what they do is unverified. A plaintext file is what ssh does for private keys, with the same defence:
  permissions, which we **enforce on read**. A loosened file is refused with the `chmod` to run, not silently used.
- **Atomic write.** Temp file created 0600, `sync_all`, `rename` over the real file: a crash leaves the old file whole, and the
  key is never in a readable file.
- **No leaks by construction.** `Secret` prints as `<redacted>`; parse errors are withheld (serde quotes the text around a
  fault, and that text is a key); a rejected paste is not echoed back.
- **A key is never sent to another provider's host.** Keys are stored per provider id and resolved by it; a test pins this.
- **Catalog URLs must be https or localhost**, enforced by a test, since the key goes to that host in the clear otherwise.

## Not handled

- Two `forge login`s at once can drop one key (read-modify-write, no lock).
- The catalog's base URLs are recalled, not tested live. A wrong one shows as a failed probe.
- `qualify` is a floor: it proves the format works once, not that the model uses tools well.
- Streaming is not probed (only usage), so a server that ignores `stream` is found at first real use.
- Unix only (file modes).
