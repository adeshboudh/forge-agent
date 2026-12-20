# Slash commands in the TUI: what opencode does

Source read: `anomalyco/opencode` branch `dev`, its Rust TUI,
`packages/cli-rs/crates/tui/src/prompt/autocomplete/mod.rs` (the popup) and
`.../parity/deviations/K04-unported-slash-commands.md` (what the TypeScript
original did). I did not read its docs page (fetch returned nothing).

- A command is registered once (id, title, optional `slash{name, aliases,
  arguments}`), and the same registry feeds the `/` popup and the Ctrl+P
  palette. Slash is a second way to reach a command, not a second command set.
- The popup opens when the prompt starts with `/`; it lists every slash
  command, alphabetical, name padded to the widest, with a description.
- Typing filters with a fuzzy ranker, at most 10 rows. Prefix matches score
  double, and a name matched through an alias shows that alias.
- Up/Down move, Tab completes, Enter runs, Esc hides. A command that takes an
  argument (`/cd`) completes to `/cd ` and then offers directories; any other
  runs at once.
- Server-defined commands (custom prompts) join the same list.

## What forge does differently

- Boundary 3 applies to us: a line starting with `/` is never a message. It is
  a command or an "unknown command" notice, like `chat.rs`. `//text` is the
  escape for a message that really starts with a slash.
- NAIVE: prefix-then-substring ranking, not fuzzy. No arguments, no custom
  commands, no frecency. Ctrl+P just types the `/` for you.
- Not yet: `/connect`, `/logout`, `/model`. They need a hidden-input mode (a key
  must never be echoed, or become a `user.message`); `chat.rs` has the rule.
