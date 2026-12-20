# The interactive chat

`forge --plain` (or `forge --resume <id>` with no prompt) starts it. Plain `forge` with no prompt opens the full-screen
interface since 2026-12-20 (`docs/notes/tui.md`); this line chat is what is left for scripts, small terminals and tests. ARCHITECTURE.md section 16 lists the
"interactive REPL" and slash commands as CLI duties; this is that. The design below is ours, from common practice.
I did not read how Codex CLI or pi structure theirs, so I make no claim about them.

## Decisions

- **One process, many runs.** Each line is a run in one open session. Reopening the session per line (`forge --resume`
  in a loop) would lose the terminals the model started with `pty_start`, which belong to the process (that tool is gone now; see `pty-pane.md`).
- **Ctrl-C stops the thing in front of you.** During a run it cancels that run and the chat goes on, because a session
  is its log and survives anything. At the prompt there is nothing to stop, so it leaves. Ctrl-D leaves too.
- **The loop renders events itself.** A separate printer task fed by a channel let the next prompt overtake the end of
  a cancelled run's output. The loop now polls the run and its event channel together and drains the channel before
  printing the prompt, so the order is the order things happened in.
- **One reader for standard input** (`src/input.rs`). The chat prompt and an approval question both want lines. With a
  blocking read per request, a question cancelled by Ctrl-C left its read waiting, and that read took the next line
  typed: your next message vanished. One thread now queues lines for the whole process, and a question that gives up
  just stops asking. The test for this fails if the old design is restored.
- **A chat needs a person.** Approvals are typed and Ctrl-C is a keypress, so piped input is a usage error (exit 2), and
  so is `--detach` without a prompt.

## Built, and not

Built: `/help`, `/exit`, `/quit`, Ctrl-D, blank lines ignored, unknown `/commands` refused instead of sent to the model.

Not built:
- `/compact` (summarize the earlier conversation now). Needs a runtime entry point that writes a checkpoint on
  demand; today compaction only happens inside the loop when the window fills.
- Sending a message to a session that is already running, from `attach`. It needs a control-socket message and a
  decision about when it lands: at the next turn boundary is safe, interrupting the current step is not.
- A foreground chat does not serve the control socket, so `forge attach` and `forge cancel` from another terminal do
  not reach it. Detached sessions do.
- The composer and slash-command popup exist only in the design sample (the Chat artboard).
