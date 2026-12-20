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
