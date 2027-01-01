# forge: commands, slash commands and keys

Written 2026-12-20 from `forge --help`, `src/tui/commands.rs`, `src/tui/keymap.rs` and each screen's own key handler.
If this file and the code disagree, the code is right: `forge <command> --help` and `/keybindings` print the live text.

Exit codes for the commands that ask before acting (`plugin`, `skill`): 0 done, 1 not done, 2 invoked wrongly
(for example no terminal to ask in and no `--yes`).

## 1. CLI commands

### `forge [PROMPT]` (no subcommand)

Runs the agent. With a prompt it does that task and prints the events. With no prompt it opens the full-screen interface, the same as `forge tui` (it needs a terminal; into a pipe it exits 2). `--plain`, `--resume <ID>`, `--detach` and the internal worker keep the old line chat or run.

| Option | What it does |
|---|---|
| `--model <MODEL>` | Model to use (env `FORGE_MODEL`). |
| `--mode <plan\|work\|auto>` | What forge may do without asking. `plan` read only; `work` asks before changes; `auto` (default) edits files and runs commands, and asks before what cannot be undone, what leaves this machine, and MCP tools (see [below](#what-auto-asks-about)). |
| `--dangerously-skip-permissions` | Asks nothing, destructive commands included. Disposable machine only. Your own `deny` and `ask` rules still count. Cannot be combined with `--mode`. |
| `--context-window <N>` | The model's window in tokens. Turns on pruning of old tool results at 75%, or at 400k tokens if that is less. Without it, the window comes from the cached models.dev list when the model is in it. |
| `--max-turns <N>` | Most model replies in one run (default 30). |
| `--max-tool-calls <N>` | Most tool calls in one run (default 100). |
| `--time-limit <SECONDS>` | Most seconds a run may take (default none). At the limit it stops and records what is open. |
| `--plain` | With no prompt, chat on plain lines instead of the full screen. |
| `--resume <ID>` | Continue an earlier session; the prompt becomes the next message. |
| `--detach` | Run in the background and print the session id. Approvals wait until `forge attach` answers them. |
| `-V`, `-h` | Version, help. |

Three hidden flags exist for forge to start itself (the worker flag that takes a session id, `--ask-user`, and the
prompt-file flag); they are not for typing.

### Sessions

| Command | What it does |
|---|---|
| `forge ps` | List sessions and what each is doing. Columns: ID, STATE, AGE, NAME, CWD. |
| `forge tui [PROMPT]` | Same as bare `forge`, kept for scripts and for `--session`. The full-screen interface: type a task, watch the agent, answer its questions. Closing it never stops the agent. Takes `--session <ID>` (watch an existing one) and the same `--model`, `--mode`, `--context-window`, `--max-turns`, `--max-tool-calls`, `--time-limit` as above. |
| `forge attach <ID>` | Watch a session and answer its approvals. Closing it never stops the session. |
| `forge cancel <ID>` | Stop a running session. |
| `forge rename <ID> <NAME>...` | Name a finished session. Several words are fine. Refused while a worker holds the log; an empty or control-character name is refused. |
| `forge undo [ID]` | Take back what the last run did to the files, commands included. Shows the list and asks first; `-y/--yes` does not ask. Without an id: the newest session of this folder. Again: the run before. Files you changed since stay as they are, and so does everything `.gitignore` names. |

### Other agents and updates

| Command | What it does |
|---|---|
| `forge agents` | List the other agent programs installed here (Claude Code, Codex, OpenCode). Nothing is run to find them. |
| `forge update` | Replace this forge with the latest release. `forge tui` checks for one at most once a day and says so; `FORGE_UPDATE_URL=off` stops that check. |

### Plugins (`~/.forge-agent/plugins/<name>/`)

| Command | What it does |
|---|---|
| `forge plugin install <TARGET>` | Install a plugin from `owner/repo`, an `https://` git address, or a folder. It clones, prints the skills and what will not load, and asks before copying. Nothing in a plugin is run. Flags: `--as <NAME>`, `-y/--yes` (needed with no terminal). |
| `forge plugin list` | What is installed, whether it is on, and what will not load. |
| `forge plugin remove <NAME>` | Delete the plugin's folder. Asks first; no undo. `-y/--yes`. |

### Skills (`.agents/skills` in the project, or `~/.agents/skills` with `-g`)

| Command | What it does |
|---|---|
| `forge skill install <TARGET>` | Like `npx skills add`: clone, show the skills, ask, copy. Flags: `-s/--skill <NAME>` (repeat; `*` for all), `-l/--list` (only list), `--path <FOLDER>`, `-g/--global`, `--as <NAME>`, `-y/--yes`. Limits: 200 files, 5 MB, depth 4. Links, `.git` and secret-looking files are never copied. |
| `forge skill list` | Skills in this project and in your home folder. |
| `forge skill remove <NAME>` | Delete an installed skill's folder. Asks first; no undo. `-g/--global`, `-y/--yes`. |

`forge help [COMMAND]` prints help for any of the above.

### Settings files that limit what runs

Both are read from your home folder only, never from a project, when a session starts.

`~/.forge-agent/permissions.json`: your own rules for `bash` commands, on top of the mode.

```json
{ "bash": { "deny": ["git push --force", "sudo"], "ask": ["rm -rf", "git push"] } }
```

- `deny` refuses the command in every mode. `ask` asks even in `auto` and with
  `--dangerously-skip-permissions`; with nobody to answer, that is a no. Deny wins. These rules never allow anything.
- A rule is a program and words that must all be there, in any order: `git push --force` matches
  `git push origin main --force`. `*` matches any characters in a word. `-rf`, `-fr` and `-r -f` are the same, but
  `-f` and `--force` are not, so write both.
- Each part of a compound command is checked, and `sudo`, `timeout`, `xargs`, `bash -c` and `$(...)` are looked into.
- A file with a mistake in it stops forge from starting a session, so a typo cannot switch your rules off.
- This stops accidents, not a determined program: a script or an encoded command hides from it. For that, add `confine`.

`"allow"` holds what you answered "always" to in `work` mode (`a` in the line chat and `forge attach`, Ctrl+Y on the screen):

```json
{ "bash": { "allow": [{ "command": "cargo test", "folder": "/home/me/project" }] } }
```

- It is that exact command in that exact folder. `cargo test foo` or `cargo test && ls` asks again.
- Forge writes these entries. To take one back, delete it; sessions that are running keep it until they end.
- `deny` and `ask` rules, destructive commands and leaving confinement come first, so "always" is not offered there.
- You allow the command, not what it runs: `cargo test` runs whatever the tests say at that moment.
- A forge older than this feature refuses to start with a file that has `allow` in it.

#### Commands in the background

In `forge tui` the agent can start a command with `background: true`, for example a long test run or a development
server. The same permission rules apply as for any command. It has no time limit, and at most 16 run in one session.

- The whole output goes to a file, `~/.forge-agent/sessions/<id>/artifacts/tasks/t1/output.log`. At 50 MB the file is
  renamed to `output.1.log` and a new one starts.
- The agent is told when the command ends. If it is idle and the screen is open, it goes on by itself, at most 10 times
  without a message from you. With the screen closed it is told with your next message.
- **Ctrl+B** moves the command that is running in the chat to the background, the agent's or your own. It is not started
  again, and it has no time limit from then on. The agent goes on at once. In tmux with its usual prefix, press it twice.
- While a command runs, the chat shows its newest lines and how long it has taken. Programs that save up their output
  when it does not go to a terminal (Python without `-u`, for one) show it late.
- `/tasks` lists them. The row under the box shows how many are running: press Down in the empty box and Enter, or
  click it.
- Esc stops the agent's run, not its tasks. Ctrl+C twice leaves everything running; Ctrl+K twice stops the tasks too.
- Sub-agents, and runs without the screen, cannot start one.

#### Shell mode

Type `!` in the empty box. The `›` becomes `!`, and what you type next runs in your shell when you press Enter. Esc, or
Backspace in the empty box, leaves it. It works before the first message too.

- Your command is not judged and not confined: the permission rules are for the agent.
- The output is shown in the chat and kept in the session's folder, like that of a background command. A long one shows
  its newest lines until Ctrl+B sends it to the background; `/tasks` shows and stops it.
- The agent reads the command and the last 100 lines it printed with your next message. It is not started by it.
- `sudo`, `ssh`, `vim`, `git commit`, `gh auth login` and the like get the real terminal: forge's screen steps aside until
  they end. For a program forge does not know to need this, type `!!` before the command.
- What the terminal shows is recorded, and what it hides is not. So type a password only once the prompt is there:
  before that, the terminal shows it. Linux needs `script` from util-linux to record such a command; on Windows it runs
  without a record.
- Each command starts in the session's folder, so `cd` does not last. Your aliases are not loaded, and variables with
  names like `..._KEY` or `..._TOKEN` are removed.

**The agent never runs `sudo`** (nor `doas`, `su`, `pkexec`, `runas`, `gsudo`), in any mode. It asks you to run the command.

#### What `auto` asks about

`work` asks about these every time too. The full lists are in `src/security/command.rs` and `src/security/destructive.rs`.

- Deleting: every `rm`, `unlink`, `shred`, `truncate`, `find -delete`.
- Git: `clean`, `reset --hard`, `restore`, `checkout --`, `branch -D`, `stash drop`, and `push` that forces or deletes.
- `dd`, `mkfs`, `terraform destroy`, `kubectl delete`, `docker volume rm`, and SQL with `DROP`, `TRUNCATE` or `DELETE FROM`.
- Any command that names `.forge-agent`, where your rules are.
- Stopping programs (`kill`), and `chmod -R`.
- What leaves this machine: `git push`, a publish or deploy, an upload with `curl`, `ssh`, and `gh` commands that change something.
- A command that names a secrets file such as `.env`, or writes to `.git`, `.forge-agent` or `.agents/skills`.
- What cannot be read: an unclosed quote, `$TOOL --flag`, `curl ... | sh`.
- MCP tools you have not marked read-only, because forge cannot see what they do. For browsers and desktop apps, see below.

It reads the command's text, so it misses a delete inside `python -c` or a script, and `> file` over an existing file.
`confine` limits both. For the ones that are not destructive you can answer "always".

`"confine"` in the same file makes the system limit every `bash` command (Linux, needs `bubblewrap`):

```json
{ "bash": { "confine": { "network": false, "write": ["~/.cargo"] } } }
```

- A command can change only the workspace, its own empty `/tmp`, and the folders in `write`. `.git`, `.forge-agent` and
  `.agents/skills` stay read-only, so `git commit` has to run outside (next point).
- `network` is off unless `true`. Credential folders in your home (`~/.ssh`, `~/.aws` and others) look empty.
- `{}` turns it on with these defaults; leaving `confine` out turns it off. If it cannot work here, forge does not start.
- When a command cannot work inside, the model can ask to run that one outside. The question then starts with
  `OUTSIDE CONFINEMENT` and shows the model's reason. It is asked every time, in every mode, `--dangerously-skip-permissions` included, and
  with nobody there to answer it is refused. Your `deny` rules still apply. Look at what a script contains before you say
  yes to it: a confined command may have written it.
- Commands still ask, unless you add `"unasked": true`: then confined commands run without a question in `work`
  mode. This includes commands that change or delete workspace files, which `edit_file` would ask about, so commit
  first, or use `forge undo`. Your `ask` rules and destructive commands still ask. It cannot be combined with `network`, and has
  no effect when forge is started in your home folder. MCP servers are not confined. This is separate from `--dangerously-skip-permissions`, which confines nothing.

`~/.forge-agent/mcp.json`: a server gets only basic variables (`PATH`, `HOME`, `LANG` and the like), not your keys. To
hand one on, name it: `"passEnv": ["GITHUB_TOKEN"]`. `"env": {"NAME": "value"}` sets one directly.

#### The browser

The agent has a browser as one of its tools, with nothing to set up: it can open a page (the app it is building on
`localhost`, or a website), read it, look at it, click, type, press keys, and read the console and the list of requests.

- It needs Node.js and an installed Chrome, Edge, Brave, Chromium or Vivaldi, looked for in that order. Without them the
  agent does not have the tools. Firefox and Safari cannot be used.
- The window has its own pointer, so your mouse does not move, and an empty profile, so it is signed in nowhere. The
  profile is gone when the session ends.
- When there is a window, a drawn pointer travels to what the agent clicks, and the element it clicks or types into is
  outlined, so you can follow along. Each of these actions takes a little longer for it.
- Nothing starts until the agent first uses it. The first time ever, `npx` downloads the driver
  ([Playwright MCP](https://github.com/microsoft/playwright-mcp), a fixed version) from npm.
- `auto` asks by risk, not by website. The agent calls each step `low` or `high` risk: looking around, searching, games and
  testing are low. Forge also looks for signs itself: a button such as "Pay", "Send" or "Delete", a password or card
  field, text that looks like a key or a card number, or a long text. If either sees a risk, you are asked, every time, and the
  question says why. The agent's "low" never cancels what forge sees.
- The agent can send several steps in one call (`browser_batch`, at most 10): type, press Enter, look. That saves a wait for
  the model at each step. Every step is still judged on its own, and the first one that needs your yes ends the batch: the
  agent has to send it alone, and you are asked. In `work` that is every step until you answer "always" for the website.
  Your `hooks` see the batch as one call.
- A pointer goes to the place of every click, choice and key before it happens. Opening an address moves nothing.
- On long visits old page readings and screenshots leave the conversation, in one go. The agent is told one reply before, so
  it can write down what it still needs. The newest 3 stay, and the session file keeps them all.
- Nothing on `localhost`, `127.x.x.x` or `[::1]` counts as a risk in `auto`. Another address on your own network, such as
  your router, is asked about once. So is a page forge cannot identify, each time.
- Forge's signs are short English lists and can miss something; then only the agent's judgment is left. The browser is
  signed in nowhere, which limits what a wrong step can do.
- `work` asks about every step, unless you answer "always" for the website; a step with a risk still asks.
- The agent reads the page as text, and takes a screenshot when looks matter. That picture goes to your model's provider
  (about 1,500 tokens each) and is kept in the session's `artifacts` folder. Past 12 pictures, all but the newest 4 are no longer sent. Only a model that
  [models.dev](https://models.dev) lists as taking images gets the tool.
- `FORGE_BROWSER=off` takes the tools away; `FORGE_BROWSER=/path/to/program` picks another Chromium browser. A Playwright
  server of your own in `mcp.json` (below) replaces this one.

#### Browsers and desktop apps

For other options of the browser driver, or for desktop apps, add `"screen": "playwright"` ([Playwright MCP](https://github.com/microsoft/playwright-mcp)) or `"screen": "cua"`
([Cua Driver](https://github.com/trycua/cua), started with `--text-only`) to a server in `mcp.json`. Forge then asks about
what a call touches, such as `click button "Save" on https://example.com`, and not only about a tool's name.

- `a` (Ctrl+Y on the screen) allows one website, or one running app, until this session's forge process ends. A website is
  scheme, host and port, so `http://` and `https://` are two. Nothing is saved.
- Reading a web page's snapshot does not ask. Saving it to a file does, as does any tool or argument forge does not know.
- For these, forge asks every time for an element in a frame from another page, one to click that was not in the last snapshot, and
  anything that takes over your real mouse or keyboard.
- Terminals are refused: typing into one would go around the rules for commands. A terminal inside an editor is not
  recognized, so think before you allow an editor.
- `readOnly` has no effect on such a server. `plan` allows only the snapshot. Its images are not shown to the model.
- On macOS, apps ask every time.

`~/.forge-agent/hooks.json`: programs of yours that forge runs at a fixed moment, whatever the model does.

```json
{
  "PostToolUse": [{ "tools": ["edit_file", "write_file"], "run": ["cargo", "clippy", "-q"] }],
  "Stop": [{ "run": ["cargo", "test", "-q"], "timeout_seconds": 300 }]
}
```

- `PostToolUse` runs after a tool call that worked; without `tools`, after each one. `Stop` runs when the model gives its
  final answer.
- Exit code 0 is silent. Any other code sends the output to the model: with the call's result, or, for `Stop`, back to
  work, at most three times. If a check still fails then, forge says so at the end.
- `run` is a program and its arguments, not a shell line. Use a name on `PATH`, or a path starting with `/` or `~/`;
  never a file in the workspace. The event arrives as JSON on stdin.
- A hook has 60 seconds unless `timeout_seconds` (up to 600) says otherwise. One that is too slow or cannot run is shown
  to you, not to the model.
- **A hook such as `cargo test` runs code the model wrote, without asking.** With `confine` on it is confined like a
  command; `"unconfined": true` lifts that for one hook, such as a desktop notification. Without `confine` it has all your
  access.
- Hooks do not run in `plan` mode or for sub-agents. A broken file stops forge from starting.

## 2. Slash commands (in `forge tui`)

Type `/` for the list; keep typing to filter; Enter runs it. "In session" means it is only offered while watching a
session. Aliases work the same as the name.

| Command | Aliases | In session | What it does |
|---|---|---|---|
| `/cancel` | `/stop` | yes | Stop the current run (the session stays). |
| `/config` | `/settings` | no | Settings: which other agent programs forge may use, and display options. |
| `/connect` | `/login` | no | Add a provider: pick it, paste its key, choose a model. Only models that forge was tested with are offered; `FORGE_UNTESTED=1` offers everything. |
| `/diff` | `/changes` | yes | Show the files the agent changed. |
| `/exit` | `/quit` | no | Leave; the session keeps running. |
| `/help` | `/?` | no | Commands and keys. |
| `/keybindings` | `/keys`, `/shortcuts` | no | Keyboard shortcuts, and where to change them. |
| `/model` | `/models` | no | Choose another model from the connected provider. |
| `/thinking` | `/effort`, `/variants` | no | How hard the model thinks before it answers. Kept per model, used from the next message on. Also asked after a model is picked. Only for models whose levels models.dev lists. |
| `/new` | | yes | Start another task (this session keeps running). |
| `/plugins` | `/plugin` | no | See installed plugins; turn one on or off; install, remove. |
| `/questions` | `/ask` | yes | Show the agent's open questions again. |
| `/rename <name>` | | yes | Name this session. `/rename` alone shows the hint. Refused while the run is going. |
| `/sessions` | `/resume` | no | Switch to another session. |
| `/skill <name>` | | no | Start a skill yourself. |
| `/skills` | | no | See installed skills; install more; remove. |
| `/subagents` | `/agents`, `/workers` | yes | The sub-agents this session started. |
| `/stats` | `/usage`, `/cost` | no | Tokens used and what they cost, day by day. |
| `/todos` | `/todo` | yes | The agent's to-do list: every item in full, its check, and how long it was worked on. |
| `/tasks` | `/background`, `/bashes` | no | Commands in the background, from every session of this folder: read the log, stop one. |
| `/undo` | `/rewind` | yes | Take back what the last run did to the files. Shows the list; `y` does it, Esc closes. Refused while the run is going. |

`//` at the start of a message sends a literal leading slash to the model.

First run: the first time `forge` opens its screen with no `quince` plugin installed, it opens the `/plugins` install
prompt with `https://github.com/adeshboudh/quince` filled in. Enter looks (a clone, nothing copied), Enter again
installs, Esc skips. It is asked once; the marker is `~/.forge-agent/offered-quince`. Delete that file to be asked again.

## 3. Key mapping

### 3.1 A note on "pty"

forge has no PTY screen any more. The PTY tools (`pty_start`, `pty_write`, `pty_close`) and the terminal strip in
`forge tui` were deleted in December 2026 (`docs/notes/pty-pane.md`). Interactive programs have no tool; the model has
`bash`, which runs one command to the end. So this section covers the slash commands that open **their own screen**
over the chat, which is what I took the request to mean. The one place a pseudo-terminal still appears is
`tests/support/tty.rs`, which runs the real `forge tui` in one for tests.

Slash commands that open no screen: `/cancel`, `/exit`, `/new`, `/rename`, `/skill <name>` (they act and return).

### 3.2 Always-on keys (configurable chords)

These come from `src/tui/keymap.rs`. They can be changed in `~/.forge-agent/keybindings.json`; the file
is read at start, so restart to apply. Only chords (a modifier or a function key) can be changed; plain keys cannot.

| Action | Default | What it does |
|---|---|---|
| `quit` | Ctrl+C | Quit, pressed twice (the agent keeps running). |
| `kill` | Ctrl+K | Stop the agent and quit, pressed twice. |
| `interrupt` | Esc | With the message box empty: deny, close the diff, or interrupt. With text in it, once does nothing and twice quickly clears it. |
| `cancel` | F4 | Cancel the run (same as interrupt). |
| `palette` | Ctrl+P | Open the command list. |
| `mode` | Shift+Tab | Next permission mode: plan, work, auto. |
| `always_allow` | Ctrl+Y | Allow the asked command, now and from here on in this folder. Only where the question offers it. |
| `newline` | Alt+Enter, Shift+Enter, Ctrl+J | A line break in the message instead of sending. |
| `clear_input` | Ctrl+L | Clear what is typed. |
| `paste` | Ctrl+V | Paste the clipboard; again, right after, opens a block as text. |
| `sidebar_wider` | Alt+Left, Alt+Shift+[ | Make the side panel wider. |
| `sidebar_narrower` | Alt+Right, Alt+Shift+] | Make the side panel narrower. |
| `file_prev` | Ctrl+Up, Alt+Up | Pick the previous changed file. |
| `file_next` | Ctrl+Down, Alt+Down | Pick the next changed file. |
| `hunk_prev` | Alt+[ | Previous hunk of the open diff. |
| `hunk_next` | Alt+] | Next hunk of the open diff. |
| `jump_to_latest` | Ctrl+End | Back to the newest line of the transcript, and follow it again. |

### 3.3 Fixed keys in the chat screen

| Key | What it does |
|---|---|
| Enter | Send; with a question open, allow. |
| Left / Right, Home / End | Move the cursor by a letter, or to the start or end of the line. |
| Ctrl+Left / Ctrl+Right | Move the cursor by a word. |
| Up / Down | Move the cursor between rows. On the first or last row: earlier / later message in the input history. Down again picks the buttons under the box (running shells, sub-agents): Left / Right between them, Enter opens, Esc or Up goes back. |
| Shift with any of these, or a mouse drag | Select. Typing, pasting, Backspace or Delete replaces what is selected. A drag copies it on release; Ctrl+C copies it too (and only then goes back to meaning quit). |
| PgUp / PgDn | Scroll the transcript (with a diff open, the diff). Home / End go to its two ends while the box is empty. |
| Scroll bar | The thin line right of the chat, there when not everything fits. Drag it, or click anywhere in its column. |
| Mouse wheel | Scroll the transcript, three lines a notch, one line at a time. While it is scrolled back a "Jump to latest" button shows under it: click it, or press Ctrl+End. |
| Ctrl + click | On a link in the agent's words: a file opens in your default text editor (the program your desktop has for plain text), a web page in your browser. Files are looked up from the session's folder; `draft.rs` alone is found too if there is only one. The editor opens at the top of the file; the line is named in the top row. |
| Mouse click | Press a button: "allow", "always" and "deny" in a question, "Jump to latest", and those for sub-agents. With a reason typed, "deny" sends it. What can be clicked gets a little brighter under the mouse, and the pointer becomes a hand (in terminals that know OSC 22, such as Ghostty, kitty and foot). Click a step to show all of its command and output, and again to close it. |
| Backspace, Delete and printable keys | Edit the message at the cursor. A pasted block counts as one letter. |
| `//` | Start a message with a slash. |

**The dot before each step** is green when it did something (a command, an edit, a click), white when it only looked
(reading, searching, a screenshot), red when it failed or was denied, and blinks while it runs.

**Steps in the chat** show everything in verbose mode (below), and otherwise a few lines: the start of the command and the first or last six lines of what came back.
Click anywhere on a step and it opens in place with all of its command and output; click it again to close it.

An edit is shown as its diff, a to-do list as a list, and the agent's questions as questions with their choices. A
command that fits on the step's own line is not repeated below it. A step that needs your yes says "waiting for you".

**Verbose mode** (`/config`, Display, "Verbose output"; on unless you turn it off) shows all of every step from the start, also of those that are
otherwise left out (the to-do list, hooks that passed). A click makes a step short, and another full again. Scrolled
back in this mode, the message that the steps on screen belong to stays at the top. All of this works the same
on the sub-agents screen.

### 3.4 Keys inside each screen

Every screen below except `/diff`, `/questions` and `/subagents` is a page in the place of the chat; the side panel
stays. In a list the wheel moves the picked row, and a click on a row does what Enter does there (Space, where rows are
marked). A page longer than the pane scrolls with PgUp, PgDn or the wheel. If the agent asks something meanwhile, the
bottom line says so.

| Screen (command) | Keys |
|---|---|
| `/help` | Up/Down scroll; any other key goes back. |
| `/keybindings` | Up/Down scroll; any other key goes back. |
| `/sessions` | Each session by its name or first message, then its state and its id. Up/Down pick; Enter open; Esc close. |
| `/config` (settings) | A page in the place of the chat. Up/Down or the wheel pick; Space, Enter or a click change; Tab / Shift+Tab, Left/Right or a click switch tabs (Integrations, Display); typing searches every tab; Esc clears the search, then goes back. |
| `/connect`, `/model` | Provider list: Up/Down, Enter, Esc. Key entry: paste the key (hidden), Enter, Esc. While it works: Esc cancels. With `FORGE_UNTESTED=1` a model id that is not listed can be typed. |
| `/thinking` | Up/Down, Enter uses the level, Esc leaves it as it was. |
| `/diff` | Esc closes; Ctrl/Alt+Up/Down pick a file; Alt+[ and Alt+] move between hunks; PgUp/PgDn scroll. |
| `/questions` | Left/Right or Tab/Shift+Tab switch tab; Up/Down move; Space marks; Enter picks (or goes to the next tab); typing fills "other"; Backspace edits; Esc or Ctrl+C closes. |
| `/subagents` | Up/Down or Left/Right pick a worker; Esc back. |
| `/stats` | Today, the last 7 days, all time, and a row for each day with use, over every session and sub-agent in `~/.forge-agent/sessions`. Days follow your computer's time zone. `in` includes `cached`. A `+` after a cost means that some replies came from a model without a listed price. Deleted logs, failed replies and the summaries made of long chats are not counted. Up/Down scroll; Esc closes. |
| `/todos` | The whole list, live, with each item's check (passed, failed, running, not run since the last edit). Opens with a click on the list's first line in the side panel too, or on the one line above the box, which is there when the panel is not. Up/Down and PgUp/PgDn scroll; Esc closes. |
| `/tasks` | Running ones first; "Earlier" opens and closes the ended ones. Up/Down pick; Enter opens a window with status, runtime and the newest 10 lines, live; `x` stops it. In the window: `l` opens the whole log (Up/Down, PgUp/PgDn; at its end it follows), Left goes back, Enter, Space or Esc closes. With one task, and that running, the window opens at once. |
| `/plugins` | Up/Down pick; Enter details; `d` on/off; `u` uninstall (press twice on the same row); `i` install (type `owner/repo` or a folder, Enter looks at it, Enter again installs); `m` marketplace (Enter looks, then Enter installs); Esc steps back. |
| `/skills` | Up/Down pick; `i` install (type the source; Enter looks, Space marks, `a` marks all, `g` toggles project/global, Enter again copies); `u` remove (press twice on the same row); Esc steps back; Esc during a clone cancels it. |

## 4. Where this is checked

- CLI text: `forge <command> --help`. Tests: `tests/cli.rs`, `tests/ps_cli.rs`, `tests/plugin_cli.rs`,
  `tests/skill_cli.rs`, `tests/rename_cli.rs`.
- Slash list, aliases and the alphabetical order: `src/tui/commands.rs` (its tests fail if the list is not sorted).
- Chords and defaults: `src/tui/keymap.rs`. The `/keybindings` screen builds its list from it.
- Screen keys: each screen's own `on_key` (`config.rs`, `accounts.rs`, `ask.rs`, `subagents.rs`, `plugins.rs`,
  `skills.rs`, `watch.rs`).

Not checked by running every key here: I read the handlers and `--help`; the per-screen keys in 3.4 for `/config`,
`/connect`, `/questions` and `/subagents` come from reading `on_key`, not from driving each screen.
