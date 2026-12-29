# File reading and path containment: how others do it

Read on 2026-12-12 from the `main` branch of each repository.

## Gemini CLI: containment

`packages/core/src/utils/workspaceContext.ts`: resolve the path to its real path, then test
containment with `path.relative` against each of several workspace directories, plus a list of
blocked path segments. It also has read-only paths added outside the workspace. Its
`resolveToRealPath` helper was not read, so its handling of dangling symlinks is unknown.

## pi: reading

`packages/coding-agent/src/core/tools/read.ts`: offset and limit paging, a line cap and a byte cap,
and a chunked path that stores only the lines truncation can show. No containment check appears in
this file; `path-utils.ts` was not read.

## What we do

One workspace root. Symlinks are followed one component at a time, so a dangling link cannot
pass as a missing file (the first implementation accepted it). Reads keep only what can be shown.
The continuation hint counts lines actually shown; the first implementation counted lines requested,
so after byte truncation the model was told to skip lines it had never seen.

Not handled: the race between checking and opening (`openat2` with `RESOLVE_BENEATH` would close
it on Linux), and paging inside one oversized line.

## Listing a directory (read 2026-12-12)

- pi (`core/tools/ls.ts`): one directory, case-insensitive sort, `/` on directories, dotfiles
  included, 500 entries or a byte cap, with a `limit` argument.
- Gemini CLI (`tools/ls.ts`): directories first, `[DIR]` prefix, honours `.gitignore` and
  `.geminiignore` and reports how many entries it hid.

We follow pi, with no `limit` argument yet. Ignore files wait for `grep`.

## Finding files (read 2026-12-13)

- pi (`core/tools/find.ts`): runs the `fd` binary, downloading it if missing. Honours `.gitignore`,
  includes hidden files, 1000 results by default.
- Gemini CLI (`tools/glob.ts`): a JavaScript glob library with ignore filtering, recently modified
  files first and the rest alphabetical.

We link ripgrep's walker (`ignore`) instead of running `fd`, so there is no binary to find or
download. Sorted by path, 500 results. Recency ordering is worth revisiting.

## Searching contents (read 2026-12-13)

- pi (`core/tools/grep.ts`): runs ripgrep; literal or regex, context lines, 100 matches by default,
  long lines clipped.
- Gemini CLI (`tools/grep.ts`): `git grep`, then system `grep`, then its own fallback, with total
  and per-file match caps and a timeout.

We search in process with the `regex` crate: no binary to find, and every file passes the secret
check first. Slower than ripgrep, with no context lines.

## Project instructions

Codex (`codex-rs/core/src/agents_md.rs`) concatenates every `AGENTS.md` from the project root down
to the current directory, within a byte budget, and loads none for untrusted projects. We read the
workspace root only, keep the 32 KiB budget, and have no trust check: a cloned repository's
`AGENTS.md` reaches the model. It cannot change permissions, but it can steer what the model reads.

## Editing files (read 2026-12-14)

- pi (`core/tools/edit.ts`, `edit-diff.ts`): exact text replacement, several edits per call, each
  unique and non-overlapping, with a fuzzy (normalised) match as fallback.
- Codex: `apply_patch`, a patch format covering several files and hunks.

We take one exact, unique replacement per call: the simplest thing that fails loudly. `.git` and
`.forge-agent` cannot be written, because a planted hook would run without any approval. Files are
replaced by writing beside them and renaming.

## Running commands (read 2026-12-14)

- pi (`core/tools/bash.ts`): detached process group, killed as a tree on abort or timeout; no default
  timeout; output accumulated and spilled to a temp file.
- Codex (`protocol/src/shell_environment.rs`): builds the child environment from a policy that can
  exclude names matching `*KEY*`, `*SECRET*`, `*TOKEN*`, and runs commands inside an OS sandbox.

We take the process group and spill file from pi and the name filter from Codex, with a 120 s default
timeout. We have no sandbox, so approval is the only control (since 2026-12-29 asked only for what the
command's text shows to be dangerous: `ARCHITECTURE.md` §10). Removing variables is not enough on its
own: a child can read `/proc/<parent>/environ`, so `forge` marks itself non-dumpable.

