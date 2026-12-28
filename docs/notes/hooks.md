# Hooks

A hook is a command the harness runs when a named event happens. The model does
not run it and does not decide whether it runs. This note is about whether forge
should have them, and under what rules. Step 1 of the order below (permission
rules) and step 2 (`PostToolUse` and `Stop`, in `src/agent/hooks.rs`) are built.

## As built (2026-12-28)

Read first: `code.claude.com/docs/en/hooks` and Codex's `codex-rs/hooks/src/events/stop.rs`.

| | Claude Code | Codex | forge |
|---|---|---|---|
| Tells the model | exit code 2, or JSON on stdout | exit code 2 with text on stderr, or JSON | any code but 0 |
| Other codes | shown as an error, action goes on | recorded as failed | do not exist: a timeout or a signal is the hook's own failure |
| A `Stop` hook that never passes | ended after 8 in a row; the hook is told by `stop_hook_active` | the hook is told by `stop_hook_active` | ended after 3, and `run.open` names the check |
| Confined | no | *not read* | yes, when commands are |

- **Any code but 0.** Rejected: code 2 only. It lets a script separate "no" from "I broke", but `cargo test` exits 101, so
  the most useful hook would do nothing without a wrapper. The cost: a hook script with a bug talks to the model.
- **Confined.** A test hook runs code the model has just written and nobody is asked. Left outside, it would be the way
  around confinement: write a test that does the harm, then finish.
- **Text for the model.** A `PostToolUse` complaint is added to its call's result before that is recorded, since nothing
  may stand between a call and its result. A `Stop` complaint becomes a message built from `hook.run`. It stays in the
  history, unlike the finish gate's reminder, because the model works on it for several turns.
- **The environment** is the one `bash` gets, credentials removed by name, not an empty one as proposed below: a build tool
  needs too many variables to list.
- **Workers do not run hooks.** The `Stop` check runs once, for the agent the person talks to, and covers their work.
- Found on the way: the token estimate and the summary skip events they do not know (`_ => ...`), so a check's output
  would have vanished at the next compaction. The compiler could not say so.

## What was read

From files on this machine, under `~/.claude/plugins/`:

- Caveman's `plugin.json` declares two hooks: `SessionStart` and
  `UserPromptSubmit`, each a `command` that runs a `node` script from the
  plugin folder. The first injects the "caveman mode" text at the start of a
  session; the second reads each user message, watches for `/caveman ...`, and
  keeps the current mode in a flag file.
- Superpowers' `hooks/hooks.json` declares a `SessionStart` hook, with a
  `matcher` (`startup|clear|compact`), that runs a shell script injecting the
  text of its `using-superpowers` skill.

The shape is the same in both: `event -> [ { matcher?, hooks: [ { type: "command",
command, timeout?, async?, shell? } ] } ]`, with `${CLAUDE_PLUGIN_ROOT}` standing
for the plugin's folder.

From memory at the time; since checked, and right: the event goes to the command as JSON on stdin; exit code 2
from a `PreToolUse` hook blocks the call and its stderr goes back to the model;
a hook may instead print JSON to allow, deny or ask. The events I know of are
`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`,
`Notification` and `SubagentStop`.

## What hooks are used for

- Put text in the context at a known moment (both plugins above).
- Veto a tool call by rule: refuse `rm -rf`, or `git push --force`.
- Run a formatter or a linter after a write.
- Run the tests when the agent says it is done, and send it back if they fail.
- Notify when the agent waits for the user.
- Keep an audit log of every tool call.

## Where they meet the four boundaries

1. **The CLI is not the agent.** A hook belongs to the runtime, not to a screen.
   A hook that only the TUI ran would not run for `forge run`, a benchmark, or a
   worker. The runtime emits the event, runs the hook, and the TUI only shows it.
2. **The runtime is provider-agnostic.** Fine: hooks see forge's own events and
   tool calls, never a provider's wire format.
3. **The model never executes anything directly.** This is the hard one. A hook
   is a program that runs with the user's rights, outside validation ->
   permission -> execute -> record. Two things follow:
   - Who may *define* a hook matters more than anything else. A hook from a
     repository or a plugin is code the user has not read, run on their machine
     the moment a session starts.
   - A hook that *vetoes* is a second permission layer. It may only make things
     stricter than the user's permission mode, never looser: a hook answering
     "allow" must not turn a denied call into an allowed one.
4. **Sessions are events.** A hook's run is an event: what ran, with what input,
   how long, its exit code, and what it changed (text injected, call blocked).
   If a hook can change what the model sees, the log must show it, or a replay
   would not match what happened.

## Rules to adopt if forge gets them

- **Only from the user's own settings.** Never from a project, never from a
  plugin. A plugin may *suggest* hooks that forge lists and the user copies in
  after reading them; it does not install them. This is why the plugin loader
  reports `hooks` as ignored. Claude Code runs plugin hooks after the user
  trusts the plugin; that is the opposite choice, and the rejected one here
  because "trust the plugin" is a decision made once, before the code is read.
- **No shell by default.** A hook is a program and a list of arguments, not a
  string handed to `sh -c`, so the event's text cannot become part of a command.
- **Short, bounded, quiet.** A timeout on each (Caveman uses 30 s), output size
  capped, and a failing or slow hook never hangs the run: the failure is an
  event, and the call carries on unless the hook was a veto, in which case it
  fails closed (the call is refused).
- **The environment is cleared** except what the event needs; no provider keys.
- **Everything is recorded** as events (rule 4 above).

## What forge already does without hooks

- The finish gate (a failing test run stops the agent from finishing) is a
  hook-shaped feature, built into the loop, with its result in the log.
- The permission modes and `resolve_for_write` are the veto hooks, written as
  code and not configurable.

So the question is not "can forge refuse `git push --force`". It is whether
users should be able to add their own rules without editing Rust. Until someone
needed that, forge had no hooks. The cheaper step, a permission rule list (deny and
ask patterns for `bash`), vetoes without running a program, and is built.

## Order if it is ever built

1. Built: permission rules, deny and ask patterns for `bash` commands, in
   `~/.forge-agent/permissions.json`. Pure data, no program runs.
2. Built: `Stop` and `PostToolUse` hooks from the user's settings only, with the rules
   above and the event recorded.
3. `PreToolUse` vetoes last, since they sit in the permission path.
4. Listing a plugin's suggested hooks, for the user to adopt by hand.

## Open questions

- Should a hook be able to *add* text to the model's context, as both plugins
  do? It is the useful part and the dangerous one: it is a way to put
  instructions in front of the model that the user never typed. If yes, the text
  should show in the transcript.
- Do workers (sub-agents) run the user's hooks, or only the manager?
