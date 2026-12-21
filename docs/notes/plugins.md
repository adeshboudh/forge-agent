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

**`forge plugin install <target>` (built).** Superpowers' README (read: `~/.claude/plugins/cache/claude-plugins-official/superpowers/
7.0.2/README.md`) gives every agent one line: `devin plugins install obra/superpowers`, `agy plugin install https://github.com/obra/
superpowers`, `pi install git:github.com/obra/superpowers`, and says updating is "somewhat coding-agent dependent". We copy the one
line; `src/plugin_cli.rs` is a front for the same `fetch_from`, `preview` and `install` as the screen, so no guard is duplicated.

- Target: an `https://` address; a folder that exists (it wins); a path starting `.` or `/` (must exist); `~/x`; or `owner/repo`,
  which means `https://github.com/owner/repo.git` only when no such folder exists. Anything else is refused with exit 2 before
  anything runs. Letters, digits, `-` for the owner and `._-` for the repo; no whitespace.
- Consent: prints the preview, then `Install X? [y/N]`; only `y` or `yes` counts, EOF is no. With no terminal and no `--yes` it exits 2
  before downloading. A name already installed is refused before cloning (the name comes from the address or `--as`).
- Text from a repository that reaches the terminal (names of files that were left out) has control characters replaced, so a file
  named with an escape code cannot move your cursor or rewrite the screen.
- Ctrl-C sets the cancel flag the clone watches: git is killed and the scratch clone deleted. Checked by hand with `timeout -s INT`.
- Exit codes: 0 installed; 1 not installed (declined, refused, failed); 2 invoked wrongly (bad target, nobody to ask).
- Checked against github.com with a throwaway `HOME`: `forge plugin install adeshboudh/quince` in a pseudo-terminal, answering `n`
  (nothing installed) and `y` (6 skills, no `.git`, no scratch left); with no terminal (exit 2, no `.forge-agent` created); twice
  (already installed).

**`forge plugin list` and `remove` (built).** `list` prints NAME / VERSION / SKILLS / STATUS (on or off), with "hooks not loaded" after
a row, sorted by name, read from disk each time; control characters in a manifest's version are replaced. `remove NAME` asks
`Remove X (N skills) from <folder>? It deletes that folder and cannot be undone. [y/N]`, and with no terminal and no `--yes` it exits 2.
The name must be one `scan` returns (a real folder directly under the plugins folder, never a link), so no path can be typed in; a
name that is not installed exits 1 and lists what is. It then calls `plugins::uninstall`, which checks the same again and also drops
the name from `plugins.json`. Checked in the real binary with a throwaway `HOME`: list empty and with two plugins (one off, one with
hooks), remove with no terminal (exit 2), `n` and `y` in a pseudo-terminal, an unknown name and `../..` (exit 1).

Not shown by a break-it: the traversal and link tests passed the first time they ran, and I did not remove a guard to watch them fail
(the earlier attempt to do that to `uninstall` was blocked, and I did not retry it another way). `uninstall` has its own check as
well, so the command's check is not the only one.

Not built: `update` (needs a record of where a plugin came from); `forge plugin enable/disable`; a marketplace entry from the command line; confirming over a pipe; stale scratch folders left
by a killed process (SIGKILL) are not cleaned up.

Not recorded: where an installed plugin came from, so there is nothing to update from yet.

**Not built yet:** a repository that holds several plugins (needs `marketplace.json` support, then picking one), search in
`/plugins`, updates, private repositories.


## `forge skill install` (2026-12-20)

Source of the design: the skills.sh CLI (`npx skills add owner/repo`, `-s`, `--list`, `-g`), read from
README mirrors found by web search, not from its code. Where the paths differ from what I know of it, I
have said so below.

- A skill is one folder with a `SKILL.md`; a plugin is a whole repository. This command finds the skill
  folders inside a source (the folder itself, `skills/`, `.agents/skills`, `.forge-agent/skills`,
  `.claude/skills`, up to two levels down so `skills/.curated/x` is found) and copies only the chosen ones.
  The search list is my own; I did not check it against skills.sh.
- Destination: `.agents/skills/<name>/` (project) or `~/.agents/skills/` (`-g`). `skills.rs` already
  records that skills.sh writes there for agents that share the folder, and `discover` reads it.
- The name is the folder's name (that is what `discover` uses), not the `name:` in the frontmatter.
- NAIVE: no lock file, so no `update` and no record of where a skill came from. skills.sh keeps one.
- Same guards as `plugin install`: https only, no credentials, nothing run, consent before any download,
  never overwrite, links and secret-looking files not copied, text from the repository cleaned.
- Evidence: 16 tests in `tests/skill_cli.rs`; break-it checks (consent off, cleaning off, secrets copied,
  overwrite check off) each failed a test. Links copied: no test failed, because a link is also refused by
  the "not a regular file" branch and by the check at copy time; three layers, so no single one is proven.
- Real run on `adeshboudh/quince` with a throwaway HOME: `--list` (6 skills), no terminal (exit 2),
  `-s clarify -s review --yes` (two folders), a second install (exit 1, already installed).

### `forge skill list` and `remove` (2026-12-20)

- `list` shows the skill folders `discover` reads (`.forge-agent/skills`, `.agents/skills`) in the project
  and the home folder; a name that appears twice is marked as hidden by the earlier one. Plugin skills stay
  with `forge plugin list`.
- `remove NAME [-g]` deletes a real folder directly under one of those, and only one the scan returned: no
  path can be typed. A link is refused; a name in both folders is not guessed; no terminal and no `--yes`
  is exit 2. `remove_dir_all` does not follow links inside (tested).
- Evidence: 25 tests in `tests/skill_cli.rs`; the real binary with a throwaway HOME (list, pty `n`/`y`,
  `-g`, unknown name).
- Not done: no break-it check on the remove guards. The classifier blocked the same kind of check on the
  plugin uninstall earlier, so I did not retry it here. The traversal and link tests passed first time
  and have not been shown to fail with a guard removed.

### The `/skills` screen (2026-12-20)

`src/tui/skills.rs`, a screen like `/plugins` over the same library calls as `forge skill install`
(`skill_cli::find`, `plan`, `copy`, `installed`), so the two cannot disagree about what is safe.

- List: name, project/global, description; a name hidden by an earlier one is marked.
- `i`: type a folder, `owner/repo` or an https URL. A URL is cloned on a thread (Esc cancels and the clone
  is deleted). Then the pick: Space marks, `a` all, `g` project or global, Enter looks, Enter copies.
  Esc steps back one level. With one skill in the source it is already marked; with none marked, Enter takes
  the highlighted one.
- Nothing is copied before the second Enter. Text from the repository goes through `render::one_line`.
- Evidence: 14 screen tests and one app test (the `/skills` command opens it; `/skill` is still its own
  command). Break-it: the already-installed check, Esc while cloning, and `g` each failed a test when disabled.
- NAIVE: no marketplace (skills.sh's catalogue
  is a website, not a file we can read), one source at a time. Not run in a live terminal; the screen is
  tested through `view()` and keys, as `/plugins` is.

### `u` on `/skills` (2026-12-20)

- Two presses of `u` on the same row; any other key cancels (the `/plugins` rule). The first press shows
  the folder and says it cannot be undone; the second deletes.
- What may be deleted is decided by `skill_cli::removal` (the name must match the scan, a link is refused,
  the folder must still sit directly in the scanned skills folder); `forge skill remove` now uses the same
  function, so the key and the command cannot disagree. `delete` is `remove_dir_all`, which does not follow
  links inside.
- Found by a test: the first wording of the question was 187 columns wide with a long path; the path now has
  its own line (its tail) and the box test covers a 64-character name.
- Evidence: 5 new screen tests (two presses, cancel by any key, last skill, a link, width). Not done: no
  break-it check on the two-press rule or the removal guards (see above for why), and not run in a live
  terminal.

## The quince plugin is not in this repository (2026-12-20)

forge is a standalone harness. The `quince` plugin (six skills and the writer and reviewer profiles) lives in
`adeshboudh/quince` and is installed like any plugin: `forge plugin install adeshboudh/quince`. The copy that used to
sit in `plugins/quince` is deleted, so it cannot drift from the real one. Nothing updates a plugin on its own: to take
a new version you remove it and install it again (`forge plugin update` is not built, because nothing records where an
installed plugin came from).

What the copy was for besides shipping: 16 tests read the skills' text (the manager tells a writer to load `build`, a
reviewer cannot edit, `clarify` says what it did not read). They are the plugin's content, so they moved to
`tests/quince_plugin.rs`, `#[ignore]`d, and run against a checkout:

    FORGE_QUINCE_PLUGIN=/path/to/quince cargo test --test quince_plugin -- --ignored

Checked: all 16 pass against a local copy of the public repository at its latest commit. The harness tests that need
a plugin (47 in `tests/plugins.rs`) build their own small ones and do not need the real one. Cost: a plain `cargo test`
no longer notices a change to the plugin's wording; whoever edits the plugin runs the line above.

### First-run offer (2026-12-20)

The first time the screen opens (no prompt, no `--session`) with no `quince` plugin installed, forge opens the `/plugins`
install prompt with `https://github.com/adeshboudh/quince` filled in (`App::offer_plugin`, `Plugins::offer`). It reuses the
whole look-then-confirm path, so nothing is copied until the second Enter, and the preview shows the commit and the skills.
Chosen over an installer step (`install.sh` running `forge plugin install`) because npm, Homebrew, Scoop, winget, AUR and Nix
run no install scripts, and over document-only because a new user may never find it. It is asked once: the marker
`~/.forge-agent/offered-quince` is written before the screen opens, so a no, a failed clone or an Esc is not repeated; if the
marker cannot be written there is no offer (it would repeat every start). NAIVE: no "ask again later", no record of which
version was offered, and `forge plugin update` does not exist, so a new version is taken by removing and installing again.
Evidence: 4 unit tests, a real-binary test in a pseudo-terminal (`tests/tui_cli.rs`: offered, nothing installed after Esc, not
offered on the second run; the other pseudo-terminal tests start as a second run), and by hand against github.com with a
throwaway HOME: Enter cloned it and showed "Install quince? 6 skills, commit d4ba106" with nothing copied.

## Bare skill names find a plugin's skill (2026-12-21)

Forge shows a plugin's skills as `<plugin>:<skill>`, but skills written for other harnesses (Claude Code, OpenCode, Pi,
installed with `npx skills add`) name each other bare: "load the `plan` skill". So `skills::find` (used by `load_skill`
and `/skill`) tries the exact name first, then a bare name that matches exactly one plugin skill. Two plugins with the
same bare name is a guess, so the answer is none and the error lists the full names. A project or user skill of the same
bare name is an exact match and always wins. A user-only skill is still hidden from the model: `load_skill` filters
before it looks. Toy part: no way yet to say which plugin a bare name should mean when two have it.
