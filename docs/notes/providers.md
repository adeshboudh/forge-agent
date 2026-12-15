# Providers: catalog, key store, qualification

Status: built and wired: catalog, key store, `qualify`, a selection store, and `/connect` / `/login` / `/logout` in the chat
REPL. A new session starts with the selected provider, key and model. **Nothing here has run against a live provider.**
Not built: a `forge login` command-line form, `/models`, switching provider inside a running session, a TUI picker.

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

## The REPL commands (`src/connect.rs`)

`/connect [provider] [--force]` (alias `/login`) and `/logout [provider]`.

**The rule that shapes it: a key must never become an event.** A line typed in chat is recorded as `user.message` and sent
to the model. The commands are handled in the chat loop *before* the runtime, and the key is read with
`Input::next_secret`, a separate path with terminal echo off. Never on the command line either: `/connect sk-...` is
refused and the refusal does not repeat the word.

- **Echo off, then the prompt.** The prompt is printed by `next_secret` after echo is disabled. My first version printed the
  prompt and then turned echo off, so a key pasted the instant the prompt showed would have been echoed. Found while writing
  the terminal test, not by reading the code. If the terminal's echo cannot be turned off the key is not read at all. A
  guard restores echo even when Ctrl-C cancels the read.
- **Nothing is saved until the model has passed `qualify`.** Order: key (hidden) -> `GET /models` (also proves the key) ->
  choose a model -> probe -> only then store the key, record the model as proven, select it. A mistyped key or an unfit model
  leaves no trace (a mutation that saves the key early fails a test). `--force` keeps a model that failed, but does not
  record it as proven.
- **A key pasted into `/logout` was echoed back** by my first version: `valid_id` accepts lowercase letters, digits and
  dashes, which is the shape of many keys. A word is now repeated only if it is a catalog provider or one we hold a key for.
- **Applies at once** (changed after a first-run bug). I first made a choice apply "from the next session" and rejected
  swapping mid-run. That left a new user stuck: `forge` with no key refused to start, so `/connect` was unreachable.
  Now the runtime holds a `Switchboard` (`src/providers/switchboard.rs`) and `/connect` or `/logout` points it at the
  provider, key and model now on disk (`LiveAccounts` in `main.rs`, which acts only if they changed). With no provider the
  chat still opens and a message says "type /connect". NAIVE: after a switch the history written for the old provider is
  sent to the new one as it is. Messages are provider-neutral, so it works, but a vendor may reject ids or lengths another
  accepted. Restricting or re-validating on a switch is not done.
- **Startup** (`main.rs`): provider = what was selected, else Meta. Key = the provider's env var, else the stored key.
  Model = `--model`, then `FORGE_MODEL`, then the selected model, then the provider's default. A damaged selection file is
  an error, not a fallback to Meta, which would send a user's code to a provider they did not choose.
- **`FORGE_BASE_URL`** now overrides the selected provider's URL for both runs and `/connect`. Whoever controls the
  environment already controls where the key goes; model output cannot reach it.

### Verified

Unit tests with a scripted backend (21), plus the real binary in a pseudo-terminal against a mock provider (4): the key is not
on the screen (with a control that the terminal does echo ordinary typing), `credentials.json` is 0600, the key and the
command are in no session log, the key is sent as the bearer token on all three requests, and a later session uses the
chosen provider, key and model. Breaking echo, the save order, or the stored-key lookup each fails a test.

### Not handled

- Chosen models must appear in the provider's list (or the list must be unavailable). A model the server does not list but
  accepts cannot be typed in.
- No paging; the list is narrowed by typing part of a name.
- Ctrl-C during the probe cancels the request, but the server may still have billed it.
- `forge login` on the command line, and a picker with a masked box in `forge tui`.
  (2026-12-16, ticket #13: the TUI picker is gone with the old TUI; `/connect`
  in the workspace chat pane covers it.)
