# Undo

`forge undo` takes back what the last run did to the files. Code: `src/undo.rs`; tests: `tests/undo.rs`.

## What was read (2026-12-28)

- **Claude Code**, `code.claude.com/docs/en/checkpointing`: saves the files its edit tools touch, at each prompt. "A file
  that only Bash commands changed isn't tracked and stays as it is." Edits by most sub-agents are not restored either. It
  can also rewind the conversation.
- **Gemini CLI**, `packages/core/src/services/gitService.ts`: a hidden git repository with the project as its work tree.
  A snapshot is `git add .` and a commit; a restore is `git restore --source <commit> .` and then `git clean -f -d`.

## Where they disagree, and forge's side

| Question | Claude Code | Gemini CLI | forge |
|---|---|---|---|
| What is stored | files its tools edit | the whole project, minus ignored files | the same as Gemini CLI |
| Changes by commands | no | yes | yes |
| A file you made since | stays | removed by `git clean` | stays |
| A file you changed since | *not read* | overwritten | stays, and is listed |

Claude Code's way is cheaper and needs no git. It was rejected because confined commands may run unasked, and what they
do is what nobody saw.

## How it works

Three trees: *before* the first change of the run, *after* its end, and *now*. Before to after is what the run did. After
to now is what somebody has done since, and those files are left alone. *Now* is recorded in the log, so an undo loses
nothing, though there is no command for the way back yet.

The snapshot is taken before the first call that may change something, so a run that only answers a question costs
nothing. On this repository (261 files) the first took 83 ms and the next 2 ms.

## What was learned

- The workspace must have no say in how git stores it. A `.gitattributes` can name a filter program or change line ends.
  `info/attributes` in forge's repository beats it, and the person's git configuration is not read.
- A run can replace a folder with a link to somewhere else. What the run made is deleted before anything is put back, and
  every folder on the way is checked not to be a link.
- On Windows `canonicalize` gives `\\?\C:\...`. Git answers "not a git repository" to that, and `/` in git's file names is
  not a separator in it. So until 2026-12-30 no run on Windows could be undone. The run only logged "no undo for this
  run", and `tests/undo.rs` ran on Unix only. The prefix is now dropped (`platform::plain`), and the tests run on both.
- The model has to be told. Its history says the files are changed, so `workspace.undo` becomes a message.

## Limits

- Ignored files, such as `.env` and `target/`, are not stored.
- A repository inside the workspace is stored as a pointer only. One without a commit cannot be stored at all: then there
  is no undo for that run, and forge says so.
- What you change while a run is going counts as the run's.
- The person's `core.excludesFile` is not read (git's default place for it is).
- On Windows, a workspace on a network path (`\\?\UNC\...`) is probably still not stored: that prefix is kept. Not tested.
- Snapshots are not deleted. They hold copies of your files, in a folder only you can read.
- In the terminal interface (`/undo`) the screen waits while git compares, and `/diff` still lists the changes that were
  undone: it is built from the tool calls, which did happen.
