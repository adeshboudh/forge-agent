# Keeping API keys out of files: the OS secret store

Status: step 1 of 3 built (2026-12-17). `src/providers/secret_store.rs`; nothing calls it yet.

## What I read
- `keyring` 4.2.0 (crates.io, source in the cargo registry). Its own docs say an
  app that wants control should link `keyring-core` plus specific store crates;
  the all-in-one `v1` feature is the simple path and picks the store per OS:
  Windows Credential Manager, macOS Keychain, Secret Service on other unix.
  `Entry::new(service, user)` then `set_password` / `get_password` /
  `delete_credential`. Missing entry is `Error::NoEntry`.
- Run for real against this machine's GNOME Keyring: the contract test passes
  (`cargo test secret_store -- --ignored`).

## Choices
- One entry per provider: service `forge-agent`, account = provider id.
- No "list providers" in the trait. Stores differ on enumeration; the connected
  set goes in settings.json (names only), a later step.
- No automatic fallback to a file. No store reachable is an error that says so.
- Errors are fixed sentences per `keyring::Error` kind, never formatted:
  `BadEncoding` / `BadDataFormat` carry the stored bytes.
- Calls block (D-Bus on Linux). Async callers use `spawn_blocking`.
- `MemoryStore`: tests, and a "do not store" session.

## Not done (next)
- Step 2: wire `/connect`, `/logout`, `resolve_key` to `SecretStore`; migrate
  `credentials.json` into it and delete the file, with a message.
- Step 3: `settings.json` holding `selected` and the connected-provider names.
- Not checked: Windows. The crate supports it; I have not run it there.
- Not checked: whether the bash tool strips provider key variables from child
  environments.

## Step 2a built (2026-12-17): `Vault` (`src/providers/vault.rs`)
`SecretStore` for the keys + `connected.json` (provider names only; folds into
settings.json in step 3). Same `get/set/remove/providers` as `Credentials`.
Key is written first, name second; `providers()` asks the store, so the store is
the truth and the list is a hint. `migrate_legacy_file`: write, read back, compare,
and only then delete `credentials.json`; a differing key already in the store, or a
store that does not keep what it was given, leaves the file untouched.
Next, 2b: switch the call sites (main.rs, tui/accounts.rs, connect.rs) to `Vault`.

## Step 2b built (2026-12-17): call sites switched
`Vault::open(dir, env)` picks the store from `FORGE_SECRET_STORE`: unset or anything
unknown = OS store; `file` = the old plaintext file (explicit opt-in, still 0600-checked);
`memory` = per-directory, in this process only (tests). Switched: `resolve_key`
(now takes `&dyn SecretStore`), `/connect`, `/logout`, `/model`, the provider picker, startup.
`move_old_keys` runs at chat startup and in `forge tui`; with `file` it does nothing
(the file *is* the store). An unreachable store at startup is a warning and "no key",
not a crash, so `/connect` can still open. Unit tests use `memory`; integration tests
that spawn the binary set `FORGE_SECRET_STORE=file`.
Not run: the real first-run migration on a real home (it would move the author's own key).
Not checked: Windows; whether the bash tool strips provider key variables from child env.
