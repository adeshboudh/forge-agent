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
| Leaving the sandbox | the model asks, with a justification | the model asks | the model asks, with a reason |
| Can leaving be approved without a person | yes, a saved command prefix | yes, an allow rule or auto mode | never |

## What was learned

- Read-only does not stop *connecting* to a socket. `/run` is emptied because the Docker socket or the session bus would
  start a program outside.
- A mount point cannot be renamed, but its parent can. Protecting `.git/hooks` alone fails to
  `mv .git old && cp -r old .git`. So `.git` as a whole is read-only, as in Codex. The price is that `git commit` fails.

- The approval used to say a command "can do anything you can" even when it was confined. The question has to state what
  this call can reach, or the person learns to ignore it.

## The way out

`bash` takes `unconfined_because`. It is one field, not a flag plus a reason (Codex: `sandbox_permissions` and
`justification`, in `core/src/tools/handlers/shell_spec.rs`), so a request without a reason cannot be expressed. The model
only asks: the dispatcher makes it a question in every mode, after the person's rules.

Rejected: retrying outside automatically after a failure. A failure is exactly what a hostile command would produce, and
the first run may already have done half the work.

Limit: the person approves a command, not the files it runs. A confined command can write `deploy.sh`, or a git hook
kept in the workspace (`core.hooksPath`), and an unconfined one can then run it.

## Running unasked

| | Codex (`core/src/exec_policy.rs`) | Claude Code (`sandbox-setup`) | forge |
|---|---|---|---|
| Sandboxed command asks | no, with approval on request | yes; "auto-allow" is a separate choice | yes; `unasked` is a separate choice |
| Still asks | commands it calls dangerous | commands matching an ask rule, some others | destructive commands (`security::destructive`), the person's ask rules |

Separate from `confine`, because it gives something up. `work` asks before each edit, and `sed -i` is an edit. Whoever
turns it on should have chosen that.

Rejected: a list of safe commands such as `cargo test`. A test runs whatever the repository says, so the name tells
nothing about what happens. The limit has to be on what it can reach.

`unasked` with `network` is refused at the start: a command could read any file that is not hidden and send it away with
nobody looking.

## Next

1. More of a grant and less of an exit: one folder, or only the network, for one command.
2. Built: undo for what an unasked command changed, see `undo.md`.
3. A seccomp filter; Seatbelt on macOS; secrets inside the workspace.
