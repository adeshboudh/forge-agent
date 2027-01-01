# TODO lists: how others do it

Read on 2026-12-14 from each repository's default branch.

| | Codex `update_plan` | Gemini CLI `write_todos` | pi `todo` (example extension) |
|---|---|---|---|
| Update | whole list | whole list | `list`, `add`, `toggle`, `clear` |
| Item | `step`, `status` | `description`, `status` | numeric `id`, `text`, `done` |
| Statuses | pending, in_progress, completed | those plus cancelled, blocked | done or not |
| One in_progress | asked in the description; no check in the handler | enforced | no such state |
| Result to the model | "Plan updated" | the numbered list | one line per action |
| State | emitted as a `PlanUpdate` event | returned for display | tool result `details`, replayed from the session branch |

Files read:

- Codex (`52c2762`): `codex-rs/core/src/tools/handlers/plan.rs`, `plan_spec.rs`,
  `codex-rs/protocol/src/plan_tool.rs`, and the Planning section of
  `codex-rs/protocol/src/prompts/base_instructions/default.md`. The handler refuses the tool in
  Plan mode.
- Gemini CLI (`1ae374f`): `packages/core/src/tools/write-todos.ts`,
  `tools/definitions/model-family-sets/default-legacy.ts` (the description) and
  `docs/tools/todos.md`. `gemini-3.ts` was not read.
- pi (`db59616`): `packages/coding-agent/examples/extensions/todo.ts`. It is an example, not a
  built-in tool; its file list shows no other todo tool.

Not checked: how Gemini CLI carries the list across compaction, how any of them remind the model
of it between calls, and what Claude Code does (closed source).

## What we do

- **Whole-list replace.** One schema, no id bookkeeping, and the latest call alone is the state.
  Rejected: pi's actions, which are cheaper per update but need every earlier call replayed.
- **Three statuses**, as Codex. An abandoned item is left out of the next list.
- **One in_progress, enforced**, as Gemini CLI. A rule only in the description is a request.
- **The list as the result**, as Gemini CLI. It costs tokens that Codex saves; the model sees what
  was recorded even before the late reminder exists.
- **Allowed in PLAN mode** (spec section 10), unlike Codex.
- **Limits** (ours, not copied): 30 items, 20 characters per id, 200 per content, one line each,
  no control characters.
- **No state in the tool.** The runtime derives the list from the session log.

NAIVE: the whole list is resent on every change, and nothing checks that a completed item was done.

## On the screen (2027-01-01)

- The side panel has the list. Where there is no panel, or a diff is in its place, one line above the input box has the
  current item. `/todos` has everything. Rejected: the list always above the box, which takes up to eight lines
  from the chat while the panel stays half empty.
- **Time per item** is taken from the times of the events in the log, so it costs no tokens. It counts while an item is
  `in_progress` and a run is going, waiting for an answer included.
- NAIVE: an item is known by its text, so a reworded one starts at zero. And a session that is opened again is read from
  its latest message on, so an item started before that has only the time since.
