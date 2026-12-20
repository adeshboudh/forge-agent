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

**Install from a folder (built).** `i` asks for a path (`~` is home; `path as name` names it), reads the folder and shows
what it would do (skills, what will not load, files, size, what is left out), and a second Enter copies it. Nothing in it is
run. `plugins::preview` and `install` refuse: a missing path or a file; a name that is not a plugin name (give one with
`as`); a plugin already installed (never overwrites; uninstall first); a folder with no skills; more than 2,000 files or
20 MB; folders deeper than 8; the plugins folder inside the source (copying into itself); a source already under the
plugins folder. Links are not copied, secret-looking files (`is_secret`: `.npmrc`, `.env`, ...) are left out, and `.git` is
skipped; all are listed as "left out". The copy is built under `.installing-<name>` (which `scan` ignores) and renamed into
place, so a failure leaves nothing half-installed. The one risk the copy cannot remove: a skill is text the model will
follow, so the screen says to read it first. The path is typed; Ctrl+V is wired to the input line only.

## Online marketplaces (looked up 2026-12-20, from web search results only)

Not verified by reading the sites or their code; counts are the projects' own claims.

- **Claude Code's own model:** a marketplace is any git repo with `.claude-plugin/marketplace.json` listing plugins (a plugin's
  `source` can be a relative path or a GitHub repo). `/plugin marketplace add owner/repo`. The name comes from the file's
  `name` field. Docs: code.claude.com/docs/en/plugin-marketplaces and `.../plugins/marketplace-reference`.
- **Agent Skills open standard:** Anthropic donated it to the Agentic AI Foundation; spec at agentskills.io. A skill is a folder
  with a `SKILL.md`, the same shape forge already reads.
- **skills.sh (Vercel):** a directory with an install leaderboard, and a CLI, `npx skills add <package>`
  (github.com/vercel-labs/skills).
- **Community registries/aggregators:** Kamalnrf/claude-plugins (MIT; claims ~12k plugins and ~63k skills), SkillMD
  (skillmds/SkillMD), askill.sh (scores each skill on safety and other axes), HOL registry (hol.org, trust scores), and
  repos such as avivsinai/skills-marketplace and Fairen/agkit that build one catalogue for Claude Code, Codex, Copilot and
  Cursor. Codex has `codex plugin marketplace add / list / upgrade / remove` and the same list/detail TUI.
- **What this means for forge:** every one of them ends in a git repo or a folder, so a clone plus `i` already installs from
  any of them today. A marketplace in forge would be a step in front of `i` (fetch a catalogue, show entries, clone one).
  It would also be where trust gets decided: these catalogues are aggregators of other people's text, and a skill is
  instructions to the model. Not started.

**Install from a git URL (built).** Typing `https://...` at the `i` prompt clones the repository on a thread (the screen
stays alive; Esc cancels), then goes through the same look-first-then-copy as a folder; the confirmation shows the address
and the commit. `plugins::fetch` is the careful part, because `git clone` is a program run on a string the person typed:

- Only `https://` with a host and no login in it. `ext::` (runs commands), `ssh`, `git@host:path`, `file`, `http`, spaces,
  control characters and anything starting with `-` are refused before git starts. The URL goes after `--`, so it can never
  be read as an option.
- `git -c protocol.allow=never -c protocol.https.allow=always -c core.symlinks=false -c core.hooksPath=/dev/null clone
  --depth=1 --single-branch --no-tags --template= --no-recurse-submodules -- URL DEST`. The environment is cleared except
  `PATH`, proxy and certificate variables; `HOME` is the scratch folder and `GIT_CONFIG_NOSYSTEM=1`, so the person's git
  config (rewrite rules, credential helpers) is not read, and `GIT_TERMINAL_PROMPT=0`. Public repositories only: a private
  one fails instead of prompting.
- 90 seconds and 60 MB on disk (`.git` included); both are checked while it runs, and the clone is killed.
- The clone lives in `~/.forge-agent/tmp/fetch-*`. Dropping the `Fetched` value deletes it, so Esc, finishing, closing the
  screen or an error all clean up (tested). A symlink in the repository arrives as a plain file (`core.symlinks=false`).
- Checked once against a real public repository over https (`octocat/Hello-World`): it cloned, gave a commit, the preview
  refused it for having no skills, and nothing was left behind. That check is not a test in the repository (it needs the
  network); the tests clone local repositories through `fetch_from` with `["file"]`.

**Marketplace file and pinned fetch (built, not on the screen yet).** `marketplace::read` parses
`.claude-plugin/marketplace.json` (shape read from three real files in `~/.claude/plugins/marketplaces/`; all 316 entries of the
largest parsed: 55 in the same repo, 260 in other repos, 1 `command` source refused). Each entry is checked before it can become
a path or URL and a failing one stays listed as refused, with the reason. `plugins::fetch_rev(url, rev, path, ...)` is what an
entry turns into:

- `Rev::Head` is the plain clone. `Rev::Branch` is `clone --branch=X` (branch or tag). `Rev::Sha` cannot use `--branch`, so it is
  `git init`, `git fetch --depth=1 URL SHA`, `git checkout --detach FETCH_HEAD`, then `rev-parse HEAD` must equal the sha or the
  fetch is an error. That check is the reason for pinning: a branch can move after someone reviewed the plugin, a sha cannot.
- Checked against github.com: a pinned sha, a branch, and a made-up sha (refused: "not our ref"). A server that does not hand
  out commits by hash fails the same way, with git's message. I did not test other hosts.
- `path` makes one folder of the repository the plugin (`Fetched::dir`), named after its last part; it is resolved and must stay
  inside the clone. Refs are re-checked in `fetch_rev` itself (a ref starting with `-` would be read as a git option).
- One 90 s / 60 MB budget covers all the git steps together.

**The marketplace screen (`m`, built).** `m` asks for a marketplace: an https address (cloned, then read) or a folder (read in
place). The list shows name, owner, count, and each entry's description; typing filters by name or description (316 entries
need it), Esc clears the filter, then leaves. Enter on an entry:

- refused entry: stays on the list and says why (nothing is fetched);
- entry inside the marketplace's own folder: read in place, confirm;
- entry in another repository: cloned at the pinned sha (or branch), then the same look-first-then-copy.

The confirmation is the trust step. It names the marketplace, the repository, the folder, and the commit, and says whether the
commit is "pinned by the marketplace" (a sha) or "not pinned: main can change" (a branch or the default). The plugin is
installed under the name the marketplace gave it, not the repository's. Esc steps back one level at a time (confirm → list →
`/plugins`), and every clone made on the way is deleted (marketplace clone when the list is left; entry clone when its confirm
is left). Checked against the real `claude-plugins-official` file on this machine: all 316 listed; picking
`adobe-for-creativity` really cloned `adobe/skills` at the file's sha and showed 15 skills; Esc left nothing behind.

What it does not do: remember marketplaces (the address is typed each time), show an entry's skills before cloning it (the
file does not list them), update, or search the web. A marketplace is only an index: the skills come from whichever
repository the author named, so the pin shows who and what, not that it is safe.

Not recorded: where an installed plugin came from, so there is nothing to update from yet.

**Not built yet:** a repository that holds several plugins (needs `marketplace.json` support, then picking one), search in
`/plugins`, updates, private repositories.

