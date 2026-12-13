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

