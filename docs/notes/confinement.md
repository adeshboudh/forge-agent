# Confining `bash`

What a command can reach, enforced by the kernel. Code: `src/security/confine.rs`; tests: `tests/confine.rs`.
Turned on in `~/.forge-agent/permissions.json` (see `docs/COMMANDS.md`), off by default.

## What was read (2026-12-28)

- **Codex**, `codex-rs/linux-sandbox/README.md`: bubblewrap plus a seccomp filter. Read-only `/`, writable roots on
  top, then `.git` and `.codex` read-only again. Own user, process and (when restricted) network namespace. `bwrap` is
  taken from `PATH` but never from the current directory. Landlock is a legacy option, rejected for file rules because
  it cannot isolate Unix sockets.
- **Claude Code**, `code.claude.com/docs/en/sandboxing`: off until turned on. Writes to the start folder and a temporary
  folder; reads most files, "including many credentials", unless denied; asks per network host. The model may ask to
  run a command outside. Its docs say plainly that it "isn't a security boundary" for that reason.

## Where they disagree, and forge's side

| Question | Codex | Claude Code | forge |
|---|---|---|---|
| Default | on | off | off, while it is new |
| Home credentials | readable unless denied | readable unless denied | a known list is hidden |
| Network | off, or through a proxy | asks per host | off, or fully on |
| Leaving the sandbox | *not read* | the model asks | not possible yet |

## What was learned

- Read-only does not stop *connecting* to a socket. `/run` is emptied because the Docker socket or the session bus would
  start a program outside.
- A mount point cannot be renamed, but its parent can. Protecting `.git/hooks` alone fails to
  `mv .git old && cp -r old .git`. So `.git` as a whole is read-only, as in Codex. The price is that `git commit` fails.

## Next

1. A way out for one command: the model asks, the person sees that it runs unconfined.
2. Then `work` mode may run confined commands unasked (ARCHITECTURE.md section 22, checkpoint 5).
3. A seccomp filter; Seatbelt on macOS; secrets inside the workspace.
