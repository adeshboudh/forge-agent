# Plugins

Read from disk, not from memory: Claude Code's and Cloudflare's plugin folders
under `~/.claude/plugins/marketplaces/` (`caveman`, `cloudflare`).

## What a plugin is in practice

- A small manifest: `plugin.json` in the root (Cloudflare) or in
  `.claude-plugin/plugin.json` (Caveman). Name, description, version, author.
- Content found by folder name, not listed in the manifest: `skills/<name>/SKILL.md`.
- The parts that run code sit in the same manifest: Caveman's `hooks` run
  `node` scripts on `SessionStart` and `UserPromptSubmit`; Cloudflare's
  `mcpServers` points at a server to start.

So "install a plugin" has two very different halves: text the model may read,
and programs that run on events. Only the first is safe to accept by default.

## What forge loads (v1)

Skills only, from `~/.forge-agent/plugins/<folder>/skills/`. User level only, so a
repository cannot bring plugins. The folder is the plugin's name; the manifest's
`name` is ignored. Skills are `<plugin>:<skill>`, so a plugin skill never wins or
loses a clash with a plain skill name. Hooks, MCP servers, commands and agents
are reported in `Plugin::ignored` and never loaded. Links inside a plugin are not
followed, and a file is read only if it still resolves inside its plugin.

## Not built

Install, list and remove commands; version pins and updates; profiles from
plugins (they can name a model or another harness, so they need approval);
hooks (a decision of their own, with the permission layer).

## The `/plugins` screen (2026-12-20)

`/plugins` lists what is under `~/.forge-agent/plugins/` and turns a plugin on or off from the keyboard, instead of a
`forge plugin add / list / remove` command line. Keys: ↑↓ pick, Enter details, `d` on or off, Esc back, then close. They are
in `/keybindings`, not on the footer.

**What Codex does** (read from `codex-rs/tui/src/chatwidget/plugins.rs`, `plugin_catalog.rs` and `cloud_plugins.rs` on
GitHub, main branch, 2026-12-20; the tail of `plugin_catalog.rs` was seen only as a summary, so details from it are second-hand):

- `/plugins` opens tabs: "All Plugins", "Installed (N)", "OpenAI Curated", one per extra marketplace, and "Add Marketplace".
  Tab toggles search. Enter opens a detail page ("name · status · marketplace" with Source, Version, Skills, Hooks, Apps,
  MCP servers). Esc closes.
- Actions: enable/disable (an `AppEvent` that asks the app-server; error text "Failed to update plugin config for ..."),
  install and uninstall ("Install this plugin now", "Remove this plugin now"), and for marketplaces `ctrl+r` remove (with a
  confirm) and `ctrl+u` upgrade (git sources). Adding a marketplace takes "owner/repo, git URL, or local marketplace path".
- Install has no confirmation step in the TUI code I read.
- **Not found:** where Codex keeps the enabled state (the `config.toml` key), and where `/plugins` is registered.
  The `codex plugin add / list / remove / marketplace` command line exists too (`codex plugin --help`, v0.177.1).

**Where forge differs, and why**

- No marketplace tabs: forge has none, and a marketplace is where code from strangers arrives. Install gets its own design.
- Enabled state is `~/.forge-agent/plugins.json` (`{"disabled": [...]}`), user level only. A project file of the same name is
  not read, so a repository cannot switch a plugin on. A file forge cannot read switches nothing off, and `set_enabled`
  never overwrites it.
- The screen reads the rows back from disk after every change, so what it shows is what the next session loads. A running
  session keeps its skill list (it is part of the cached prompt); the screen says so.
- Each row says what forge will not load ("hooks not loaded"), so a plugin never looks like it does more than it does.

**Uninstall (built).** `u` asks ("Delete X (N skills) from disk? It cannot be undone."), a second `u` in a row deletes, any
other key cancels. `plugins::uninstall` only takes a name that `scan` returns: a real folder directly under the plugins
folder, never a link; it checks the folder's real parent again; `remove_dir_all` removes a link inside a plugin without
following it (tested with a link to a folder outside). It also drops the name from the disabled list, so a plugin put back
later starts on. There is no trash and no undo. A session that is already running may still list the plugin's skills;
loading one then fails because the file is gone.

**Not built yet:** install from a local folder (`i`), and search (Codex's Tab) once the list is long.
