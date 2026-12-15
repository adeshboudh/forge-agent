# Steering: a message sent to a session that is already running

> 2026-12-16, ticket #13: the watch-pane half of this is deleted with the old
> TUI. Messaging a running session now goes through the workspace chat pane
> (`say_session`); parity is mapped in `docs/notes/old-tui-parity.md`.

Today a session takes one prompt, runs to a stop reason, and ends. `forge` (chat) starts a new run per message and
waits for each to finish. Nothing lets a person say "no, use the other approach" to a run in flight, and `forge tui`
cannot type into a session at all. This note is what two real systems do, read before choosing.

## What pi does (`badlogic/pi-mono`, `packages/agent/src/{agent,agent-loop,types}.ts`)

Read in full through raw GitHub. Short quotes; the rest is paraphrase.

- Two queues on `Agent`: `steer(message)` ("Queue a message to be injected after the current assistant turn finishes")
  and `followUp(message)` ("Queue a message to run only after the agent would otherwise stop"). Each has a mode,
  `"one-at-a-time"` (default) or `"all"`, deciding how many messages one drain takes.
- `prompt()` while a run is active throws ("Use steer() or followUp() to queue messages"). Two callers cannot both start.
- Steering is polled at the start of `runLoop` and after each turn (the assistant message **and its whole tool batch**
  have finished). The messages go into the context before the next model request. **Tool calls are not skipped**; the
  `types.ts` doc says so. Nothing polls mid-batch.
- A steering message keeps the inner loop alive (`while (hasMoreToolCalls || pendingMessages.length > 0)`), so one sent
  while the model was giving its final answer forces another turn instead of being lost.
- Follow-ups are polled only when the loop would otherwise stop.
- A queued message is **in no event and no transcript** until it is injected, when it appears as `message_start` /
  `message_end` just before the next request. Before that it lives in an in-memory `PendingMessageQueue`.
- `abort()` does **not** clear the queues. After an abort, `continue()` drains steering, then follow-ups.
- Not read: the coding-agent session layer, so how a session file records it is unknown.

## What Codex CLI does (`openai/codex`, `codex-rs/core/src/session/`)

The layout has moved since older write-ups (`core/src/codex.rs` is gone). Read via raw GitHub; the fetch returned only
the first ~39k characters of the bigger files, so items marked *[summary]* are a model's summary of the rest, not code.

- Input that arrives mid-turn is **steered into the running turn**: `turn_input::admit` decides whether input "starts a
  turn, steers an active turn, or is rejected". `start_or_steer` tries `steer_input` first and starts a new turn only
  when there is no active one.
- Only regular turns accept a steer; review and compaction tasks reject it *[summary]*. A steer names the turn it
  expects (`expected_turn_id`) *[summary]*, so a message aimed at a turn that has already ended is refused, not
  delivered to the next one by accident.
- Draining is at the **top of each loop iteration in `run_turn`, before the sampling request is built**:
  "Pending input is drained into history before building the next model request."
- **Where it disagrees with pi:** a watcher cancels the in-flight sampling stream as soon as a user steer arrives
  (inferred from `SamplingInterrupt`; wiring only partly visible). Pi waits for the turn to end; Codex preempts the model's
  reply.
- The input is recorded when it is drained (`PersistContext::SteeredUserInput`), not when it is queued. A steer that
  arrives during a final answer makes the turn loop again (`needs_follow_up` includes pending input).
- `Interrupt` drops queued user input (`clear_pending`). This is the opposite of pi's abort.
- Not verified: the TUI's key bindings, and whether a message typed mid-turn goes to `pending_steers` or to a queue
  that waits for the turn to end. Both exist in `chatwidget.rs`.

## Where they agree and where they split

Agree: input is queued and **drained at a request boundary, before the next model call**, never inside a tool batch;
a message that arrives as the model finishes extends the run; the queued text becomes a conversation item at the moment
it is drained, not when it is typed.

Split: (a) preempt the reply in flight (Codex) or wait for it (pi); (b) what a cancel does to the queue (Codex drops,
pi keeps); (c) pi has a second, lower-priority queue for "after you are done".

## Our choice (built)

- **Drain at the top of the turn, as pi does**, after compaction and before the reminder (the context builder only
  sends a reminder that is the last event, so a user message must be emitted before it).
- **Rejected: preempting the model's reply (Codex).** It needs a cancellation path inside the provider stream, and a
  half-streamed reply would have to be recorded or discarded. Cost: a steer waits for the current reply and tool batch,
  which for a long bash command can be minutes. `F4` already stops that.
- **Rejected for now: a second follow-up queue.** One queue; a message that arrives as the model gives its final answer
  starts another turn (both systems do this). Without it, a message sent a moment too late would be lost.
- **Queued messages are not in the log.** The log is what happened; a message the model has not seen did not happen
  yet. It becomes `user.message` when drained. The cost is that a crash loses queued text, as in pi; `forge tui` keeps
  the draft until the socket acknowledges it, so a refused send is not lost.
- **The socket gets `Request::Say { text }`.** One more op beside `approve` and `cancel`. A session that is not running
  refuses the connection, so the TUI knows the message was not taken.
- Cancel clears the queue (Codex), because a message typed for a run that was just cancelled is more likely stale than wanted.

## As built

- `agent::inbox::Inbox`: a mutex-guarded list. The control socket pushes (`Request::Say { text }`), the loop drains.
  The runtime knows the queue, not the socket (boundary 2).
- The drain is at the top of every turn, after compaction and before the reminder. A final answer with a non-empty
  queue does not end the run; the loop goes round again (`done && inbox.is_empty()`).
- `Cancel` empties the queue before it cancels. Blank messages are dropped at the door.
- Tests pin the *trace*: `call, result, user:use B instead, assistant:switched`, and the second request's roles
  (`system, user, assistant, tool, user`). Two mutations each fail a test (final answer ignoring the queue; cancel keeping it).
- In `forge tui`: `i` starts typing; while typing no letter is a command, so "yes" cannot approve a question (tested,
  and a mutation of it fails three tests). Enter sends, Esc stops typing, the draft survives a refused send, and the
  header shows `N queued` until the log shows the message (or the run ends).
- Only a `--detach` worker has a socket, so only a worker can be steered; a foreground run or a chat cannot.

## Denying with a reason

With a question open, `i` types the reason and Enter denies the call and sends it. The dialog says so (`i deny and say why`).

- **Built from what exists:** a `Say` followed by an `Approve { allow: false }`. The model reads the refusal as the
  call's result (`Permission denied: the user declined this call`), and the reason as the next user message, because
  the queue drains at the top of the next turn. A loop-level test pins the trace (`call, result, user:reason, assistant`)
  and the roles in the next request.
- **Order matters:** the reason is sent first. The denial lets the loop move on, and a reason sent after it could miss
  the next turn's drain and arrive a turn late. The test for this is a race by nature: with the order swapped it fails
  6 runs in 9, not every time.
- **Rejected: put the reason on the call's result (or the `approval.decision` event).** It ties the reason to the call
  exactly, which is what Claude Code appears to do (observed behaviour, not read from source). It needs `Approver` to
  return more than `ApprovalChoice`, a new field on the event, and every implementer changed. Cost of ours: the
  reason is a separate user message, so the model infers which call it is about from adjacency.
- If the reason is sent and the denial then fails, the reason stays queued and the dialog stays open; `n` still works.

## What breaks next

- A session that already ended (`run.end`) cannot take a steer; resuming it with a new message is `forge --resume`.
- Messages sent during a pending approval wait behind it: nothing drains while the loop is blocked on the question.
- No ordering guarantee between two viewers typing at once beyond arrival order at the socket.
- No ack that the model has seen it, other than the `user.message` event appearing in the log.
