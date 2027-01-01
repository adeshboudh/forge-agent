# Goals, steps and checks

Status: parts 1 to 3 are built (commits `543f8fa`, `e1f19fd`, `5ceb241`, `0f18bff`, `8552788`).
Part 4 is not. None of it is measured yet: the tests show the mechanism works, not that it
raises the SWE-bench score. Built differently from the text below: the gate's reminder and the
`run.open` event read the same facts (`reminders.rs`, `unfinished`); a check is matched by
command text (`shown_by`); a check's result in the panel is read from the log by the watch screen.
Not built: the model-facing "say what is open" wording beyond the system prompt line, and a
setting to switch the gate off.
Earlier status line: Vocabulary is in `GLOSSARY.md` (**goal**, **step**, **check**).
Why it is wanted: `swe-bench-failures.md`. Of the three failed runs, two ended with the agent
believing it was done while its own last test run had failed or a to-do item was still open.

## The problem

Today the model writes a to-do list (`todo_write`) and decides for itself when it is finished.
Nothing outside the model knows whether a step was achieved. Observed in the failed runs:

- `sympy-11400`: a step "implement `_print_sinc` (and `_print_Relational` if needed)" was marked
  completed with the second half undone, and the final message showed output it had itself called
  invalid C.
- `sympy-11897`: three previously passing tests were broken, its own last test run printed
  `False`, one step was still in progress, and the run ended only because the turns ran out.
- `sympy-12171`: nothing wrong on the harness side. The issue text and the hidden test disagree.
  No check the model writes would catch this, because the check encodes the model's reading.

## What others do (from research earlier in this work; no source gave effect sizes)

| | Mechanism |
|---|---|
| SWE-agent | `review_on_submit_m`: on submit, shows a checklist and the diff, and the model must submit again. Its instance template says to reproduce the problem first. |
| Claude Code | `Stop` and `SubagentStop` hooks can return `decision: "block"` with a `reason`, and `stop_hook_active` guards against looping. A cap of 8 consecutive blocks was reported to us but is unverified. |
| Agentless | Generates reproduction tests and picks among candidate patches by running them (regression tests too). |
| OpenHands | An experimental critic model scores the result at `FinishAction`, with a threshold and a limit of 3 iterations. |
| Codex, Gemini CLI, pi | To-do tools are plain lists with statuses. No check attached (`todo.md`). |

Not looked at: spec-driven and plan-mode tools that attach tests to steps; how mini-SWE-agent
decides it is complete.

## Design

Four parts, in the order they should be built. Each can be used without the ones after it.

### 1. The finish gate (smallest, build first)

Where: `src/agent/runtime.rs`, at `done && self.inbox.is_empty()`. That spot already has a second
path, "a message arrived during the answer, so go another turn". The gate is a third reason to go
another turn instead of `StopReason::FinalResponse`.

It reads facts from the session log, as `reminders.rs` does for the to-do list. It does not ask the
model. When the model gives a final answer the gate looks for:

1. a to-do item still `pending` or `in_progress`;
2. a file edit after the last command that looks like a test run;
3. the last test run failed.

If any holds, forge adds one reminder naming the facts and runs another turn. **Once per run**, as
Claude Code's `stop_hook_active` does: a second gate that blocks again would trap a model that
cannot satisfy it. The second final answer ends the run.

If turns run out (`MaxTurns`, as in `sympy-11897`) the run cannot ask again. Forge itself appends
the open facts to the end of the final output, so the person reads "3 steps open, last test run
failed" without trusting the model to say it.

**Limit.** "Looks like a test run" is matched on the command text (`pytest`, `cargo test`, and so
on). That is crude: a script called `check.sh` is missed, and `echo pytest` is a false hit. The
fix is part 3, where the model names the command.

### 2. The end-of-run report

The final message has a fixed shape: done, not done, unverified. Forge builds the "not done" and
"unverified" parts from the same facts as the gate and shows them whether or not the model wrote
them. It takes the place of `sympy-11400`'s "correctly yielding 1 at 0".

### 3. Steps that carry checks

A step may carry a **check**: the command to run and, optionally, what it should print.

```
todo_write items: [{ id, content, status, check?: { command } }]
```

- The goal is written as the first step, with a check that **fails now**. That is
  "reproduce first": the model must show the problem before changing code, and the check proves
  it later.
- A second check, run before any edit, records what **passes now**. That is the regression check.
  It is what would have caught the three broken tests in `sympy-11897`.
- **What counts as a run** (2027-01-01). The command itself, or that command followed by `&& ...` (`reminders::shown_by`).
  In a recorded session the model ran the right check five times as `check && echo CHECK_PASS`, and exact matching refused
  each one. `check | tail`, `check; echo` and `check || true` still do not count: they succeed when the check fails.
- **Freshness.** A step with a check may be marked `completed` only if the log holds a run of that
  check command, after the last edit, with a success exit. Otherwise `todo_write` refuses the
  update with the reason, in the tool result, so the model sees it at once. This is the same
  mechanism as "one in_progress, enforced" that the tool already has.
- Progress is shown in the right panel. A failed check gets a line of its own under its step; the others
  (passed, running, not run since the last edit) are on the page `/todos`.

**What this cannot do.**

- Forge cannot write the checks. The model does, so a check only encodes the model's reading of
  the goal. `sympy-12171` would pass its own check and fail the hidden one.
- A check that is too weak passes. A check the model can edit can be edited until it passes.
  Mitigation to consider: report when a check command's own file changed after it first failed.
- Run time. A check that takes minutes is run many times. Needs a per-check timeout.

### 4. Reviewer sub-agent (later)

A second run with a fresh context, read-only profile, given the goal and the diff and asked what is
missing. It needs the sub-agent launcher (`subagents.md`, step 4) and costs a second run. SWE-agent
and OpenHands both do a version of this at submit time. No numbers from either. Decide after parts
1 to 3 are measured.

## How to know it helped

The five Lite tasks are too few. Plan:

- About 30 Lite tasks across several repositories. Tune on half, report on the other half.
- Run the baseline twice first to see how much one task varies between identical runs.
- Count more than "resolved": previously passing tests broken, final messages that claim done while
  a check fails, and cost per task.

The disk limit (about 4 GB an image) means removing each task's image after grading.

## Open questions

- Should the gate apply in plan mode, where nothing is edited? Probably not: no edits, nothing
  to verify.
- Should the person be able to switch the gate off (`/config`)? It costs a turn per run. Leaning
  yes, on by default, as a setting in `settings.json`.
- Is one gate retry enough? The failed runs suggest the model may argue past a reminder. Only a
  measurement can say.
- Where do checks live when a run resumes? In the log, like the list. Nothing else is needed.

## Not decided here

- The exact set of command patterns that count as a test run for part 1.
- Whether `check` in the tool is an object or a bare command string.
