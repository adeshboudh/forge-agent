<p align="center"><img src="assets/logo.svg" alt="forge: an anvil with a spark" width="96"></p>
<h1 align="center">forge</h1>

<p align="center"><b>A coding agent for your terminal, written in Rust.</b><br>
It explores your code, edits it, runs commands and tests, and asks before anything that cannot be undone.</p>

<p align="center">
<a href="https://github.com/adeshboudh/forge-agent/releases/latest">Releases</a> ·
<a href="#install">Install</a> ·
<a href="#benchmark">Benchmark</a> ·
<a href="docs/ARCHITECTURE.md">Architecture</a> ·
<a href="CONTRIBUTING.md">Contributing</a>
</p>

```text
$ forge "the tests in tests/parser fail after the last merge; find out why and fix it"
```

forge runs the loop you would run yourself: read the code, make a change, run the tests, read the
failure, try again. Every tool call goes through validation and a permission check before it runs.
Every run is a log you can read, resume and replay.

## Why forge

- **One small binary.** No Node or Python runtime. Linux, macOS and Windows.
- **Only models we tested.** You bring the key; forge offers the models that we ran in it ourselves.
  Today that is Meta's `muse-ember-1.1`. DeepSeek, Grok, OpenAI and Anthropic are next
  ([where each stands](docs/notes/releasing-models.md)).
- **Permissions in code, not in the prompt.** What cannot be undone or leaves your machine asks
  first; with `--mode work`, every change does. `plan` mode is read only. A system prompt is not a
  security boundary, so the check is not in the prompt.
- **Runs you can leave.** `--detach` runs a session in the background. `forge tui` shows every
  session, lets you watch one, answer its approvals and steer it. Closing the screen never stops it.
- **Sessions are event logs.** One JSON event per line, so a run can be resumed, replayed, costed
  and audited with `grep`.
- **A finish gate.** If the model says "done" while its own to-do list has open items, or the last
  test run failed, forge sends it back once and records what was left open.
- **Keys in your OS secret store**, not in a file.

## Install

Linux or macOS. This downloads a prebuilt binary from the latest GitHub release, checks its sha256,
and puts `forge` in `~/.local/bin`:

```bash
curl -fsSL https://raw.githubusercontent.com/adeshboudh/forge-agent/main/scripts/install.sh | sh
```

Windows (PowerShell). The same, into `%LOCALAPPDATA%\Programs\forge`, which it adds to your user PATH:

```powershell
irm https://raw.githubusercontent.com/adeshboudh/forge-agent/main/scripts/install.ps1 | iex
```

Homebrew (macOS and Linux), once the tap exists: `brew install adeshboudh/forge/forge-agent`. Each release
attaches `forge-agent.rb`; it is copied into the tap repository `adeshboudh/homebrew-forge` as
`Formula/forge-agent.rb`.

Windows package managers, Arch and Nix: each release attaches the file for each, and a person puts it where
that manager reads it (see `docs/notes/distribution.md`). None of those is published yet:

```powershell
scoop bucket add forge https://github.com/adeshboudh/scoop-forge; scoop install forge-agent
winget install adeshboudh.forge
```

```bash
yay -S forge-agent-bin      # Arch (AUR)
```

From npm or bun (Linux, macOS and Windows, x64 and arm64; not Alpine or other musl systems). The package only
starts the right prebuilt binary, which comes in a package of its own, so no install script runs:

```bash
npm install -g @adeshboudh/forge-agent
bun add -g @adeshboudh/forge-agent
```

Or build it: `cargo install --git https://github.com/adeshboudh/forge-agent` (Rust 1.91 or newer).

Read a script before piping it to a shell. The checksum catches a corrupted download, not a
compromised release. To update later, run `forge update`. It leaves a forge from cargo,
npm, bun, Homebrew or Scoop, or a development build, alone and says which command to use instead.

The terminal interface says when there is a newer release, on the start screen and after you quit. It asks GitHub at most
once a day and installs nothing by itself. `FORGE_UPDATE_URL=off` turns the check off.

## Quick start

```bash
forge                      # the full-screen interface; the first time, type /connect
forge "read Cargo.toml and explain what this project does"
forge --plain              # no prompt, on plain lines instead of the full screen
```

`/connect` asks for a provider, a key (not shown) and a model. A key set in the provider's
environment variable is used in preference to a stored one.

| Command | What it does |
|---|---|
| `forge [PROMPT]` | One run for a prompt. Without one, the full-screen interface (`--plain` for a line chat) |
| `forge tui` | The same screen; `forge tui --session <id>` reopens one |
| `forge ps` | List sessions and what each is doing |
| `forge attach <id>` | Watch a running session and answer its approvals |
| `forge cancel <id>` | Stop a running session |
| `forge agents` | List other agent programs installed here. Nothing on your PATH is run to find them |
| `forge rename <id> <name>` | Name a finished session (`forge ps` shows it; the default is its first message) |
| `forge update` | Replace this forge with the latest release |
| `forge plugin install <target>` | Add skills from a plugin: `owner/repo` (GitHub), an `https://` git address, or a folder |
| `forge skill install <target>` | Add single skills, like `npx skills add`: `-s NAME` picks, `--list` shows, `-g` is global |
| `forge skill list` / `remove <name>` | What is in `.agents/skills` (project and home); delete one (asks first, `-g` for home) |
| `forge plugin list` | What is installed, whether it is on, and what will not load |
| `forge plugin remove <name>` | Delete an installed plugin's folder (asks first; no undo) |

### Plugins

The first time the screen opens, forge offers the `quince` plugin (skills to clarify, plan, build and review). It
reads the plugin first and copies nothing until you confirm, asks once, and never updates it for you. Skip it and
install it later with the line below.

A plugin is a folder of skills. One line installs one from GitHub:

```bash
forge plugin install adeshboudh/quince
```

It looks first: it clones the repository, prints the skills it holds, what will not load (hooks, MCP
servers: they run programs, so forge lists them and never starts them) and what it left out (links,
files that look like secrets), then asks `Install quince? [y/N]`. Nothing is copied before the `y`, and
nothing in the plugin is ever run. With no terminal (a script) it refuses unless you add `--yes`, and it
refuses before it downloads anything. `--as NAME` names it. It never overwrites: an installed name must
be removed first. Only public `https://` repositories are cloned. `forge plugin list` shows what you have; `forge plugin remove NAME` deletes one after a `[y/N]` (or `--yes`),
and to update a plugin you remove it and install it again. The same things are in the TUI: `/plugins`,
then `i` (install) or `m` (a marketplace).

### Skills

One skill is a folder with a `SKILL.md`. This works like `npx skills add` from skills.sh:

```bash
forge skill install adeshboudh/quince --list          # what is in it, nothing copied
forge skill install adeshboudh/quince -s clarify      # one skill, asks [y/N] first
forge skill install adeshboudh/quince -s '*' -g       # all of them, for every project
```

It looks in the folder itself, `skills/`, `.agents/skills`, `.forge-agent/skills` and `.claude/skills`
(and in `--path FOLDER` if you name one). Skills go to `.agents/skills/<name>/` in this project, or
`~/.agents/skills/` with `-g`, where forge and other agents that share that folder read them. Like
`plugin install`, it shows the repository and commit first, asks before copying, refuses with no
terminal unless `--yes`, never overwrites, and never copies links or files that look like secrets.
`/skills` in the TUI lists them, `u` removes the highlighted one (press it twice), and `i` installs (a folder, `owner/repo` or an https URL; Space marks, `g` flips project/global, Enter looks, Enter copies). `forge skill list` shows what loads and where; `forge skill remove NAME` deletes a skill's folder after a `[y/N]` (`-g` for the home one). There is no `update` yet: remove it and install it again.

Chat commands: `/help`, `/connect`, `/model`, `/thinking`, `/config`, `/sessions`, `/new`, `/rename`, `/skills`, `/logout`, `/exit`.
Ctrl-C stops the current run; Ctrl-D leaves.

### Modes

| `--mode` | What forge may do without asking |
|---|---|
| `plan` | Read only |
| `work` | Ask before every change (confined commands can be [an exception](docs/COMMANDS.md)) |
| `auto` (default) | Edit files and run commands. Asks before what cannot be undone (`rm`, `git reset --hard`), what leaves your machine (`git push`, a publish) and MCP tools. It judges a command by its text, so it catches accidents, not a hostile script: use `plan` for code you do not trust |

`--dangerously-skip-permissions`, in place of `--mode`, asks nothing. Only for a disposable machine or container.

In `work`, answer `a` (Ctrl+Y on the screen) to always allow that exact command in that folder. For a
[browser or desktop app](docs/COMMANDS.md#browsers-and-desktop-apps), `a` allows that website or app for the session.

Other flags: `--model` (or `FORGE_MODEL`), `--max-turns`, `--max-tool-calls`, `--context-window`
(prunes old tool results at 75% of the window, at most 400k tokens), `--detach`. `FORGE_BASE_URL` points forge at a
different server, which must speak the protocol of the chosen provider.

## What it can do

**Tools:** `list_directory`, `find_files`, `grep`, `read_file`, `edit_file`, `write_file`, `bash`,
`todo_write`, `load_skill`, `subagent` and `stop_task`.

**Shell mode.** Type `!` to run a command yourself, `sudo` and `ssh` included. The agent sees the
output with your next message. It never runs `sudo` itself; it asks you to.

**Commands in the background.** In `forge tui` the agent can start a long test run or a development
server and go on working, and Ctrl+B moves a command that is already running there. The output is kept in a file, the agent is told when the command ends, and
`/tasks` shows and stops them.

**Context:** it loads `AGENTS.md` from the current directory and offers skills from
`.forge-agent/skills/` (in the project or your home directory). Long sessions are compacted in two
tiers so a run does not fall over when the window fills.

**A task list with checks.** The model keeps a to-do list. A step can carry a check command, and
marking it done needs that command to have passed since the last edit. The list shows in the
right-hand panel of `forge tui`, with each step's check result.

## Benchmark

SWE-bench Lite, 20 tasks (every 15th of the 300), model Muse Ember 1.1, up to 100 turns and 20
minutes per task, in each task's own Docker image **with no internet**. Graded by SWE-bench's own
`swebench eval`.

| Build | Resolved | Cost for all 20 |
|---|---|---|
| forge before the finish gate (`1772e1e`) | **11 / 20 (55%)** | $1.20 |
| forge with the finish gate and checks (`8552788`) | **12 / 20 (60%)** | $1.36 |

How to read this:

- **It is a small sample.** On 20 tasks the uncertainty is roughly plus or minus 20 points, and each
  build ran once. A one-task gap is inside run-to-run variation. The finish gate and checks show no
  effect in either direction yet.
- **Most of the score is the model's.** The comparison between the two builds is the part that
  isolates the harness.
- **The first attempt was thrown away.** Its containers had internet, and some runs fetched the
  upstream fix. That run scored 15 and 14 of 20. The runner now cuts tasks off from everything but
  the model API; see [`docs/notes/swe-bench-ab.md`](docs/notes/swe-bench-ab.md).

Setup, how to rerun it, and what was learned the hard way: [`docs/notes/swe-bench.md`](docs/notes/swe-bench.md).
The runner is outside forge on purpose: `bench/swe/run.py` starts forge as a program, once per task.

## How it works

One loop: **build context, call the model, run the approved tools, append the results, repeat.**
Four boundaries keep it clean, and breaking one is the main thing review looks for:

1. **The CLI is not the agent.** The runtime emits events; the screens only render them.
2. **The runtime is provider-agnostic.** Provider code lives only in adapters.
3. **The model never executes anything directly.** Every call goes through registry lookup,
   validation, permission, execution, truncation and recording.
4. **Sessions are events, not messages.** JSONL, one event per line.

The full spec is [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md). The reasoning behind each piece, and
what real agents do instead, is in [`docs/notes/`](docs/notes/).

## Know before you run it

- **Commands are not confined unless you turn it on** ([`confine`](docs/COMMANDS.md), Linux). Without it, a command
  that runs can do anything you can. `auto` finds destructive commands by their text, so it misses a delete
  inside a script. Use `--dangerously-skip-permissions` only in a container or a throwaway machine.
- `read_file` contents are sent to the model. Files that look like secrets by name (`.env`,
  `*.pem`, `*.key`, SSH keys and similar) are refused, but a secret inside any other file is not
  detected.
- Check your provider's terms for how it uses your prompts and files. Some discounted models are
  offered in exchange for training on them; forge tells you when it knows a model is one.
- Stored keys live in Windows Credential Manager, or GNOME Keyring or KWallet on Linux. On a
  machine with no secret store, `FORGE_SECRET_STORE=file` keeps them in a file only you can read.
  Sessions are logged to `~/.forge-agent/sessions/`.

## Status

Checkpoints 1 to 4 of the plan are done: the read-only core, mutations and permissions, execution
control with a terminal tool, and compaction with background sessions. Next is subagents and
isolation (an OS sandbox among them). The roadmap is in
[`docs/notes/roadmap.md`](docs/notes/roadmap.md).

## Contributing

Issues and pull requests are welcome. Start with [`CONTRIBUTING.md`](CONTRIBUTING.md): how to build
and test, the four boundaries, and how a change gets reviewed. To run the project from source:

```bash
git clone https://github.com/adeshboudh/forge-agent && cd forge-agent
cargo run -- "list the files in this repo"
```

## License

MIT
