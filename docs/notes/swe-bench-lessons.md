# SWE-bench: what to change in the agent, and what to do differently next time

Written 2026-12-18 for the agent update that follows. Evidence is in `swe-bench-failures-clean.md`
(how each task failed), `swe-bench-by-task.md` (the table), and `swe-bench-ab.md` (the A/B and the
internet leak). Score to quote: **old 11 of 20, new 12 of 20** on Lite, one run each, network
closed. That is a pipeline check, not a measurement of the finish gate.

## Changes to the agent, in the order the traces support them

Each one says what to build, the trace that shows the need, and how we will know it worked.

1. **Keep a turn for the finish gate, and warn earlier than "last turn".**
   - Why: 5 of the 6 new-build runs that ended with open work were on turn 100, so the gate had
     no turn left to ask. It fired once in 20 tasks.
   - Build: reserve the final turn (or two) so the gate can act, and add a reminder at about 80%
     of the turn budget that names the open to-do items.
   - Done when: a test with a fake provider that reaches the cap with an open item still gets one
     gate request, and a run near the cap gets the early reminder.

2. **Give forge a wall-clock budget.**
   - Why: two runs were killed at 20 minutes with no answer and no `run.end` or `run.open`
     (old matplotlib-18869, new sphinx-7686). forge counts turns and calls, not time.
   - Build: an optional time limit with a reminder before it, and a `run.end` (reason: time) plus
     `run.open` written when it is reached, instead of being killed from outside.
   - Done when: a test with a fake clock hits the limit and the log ends with `run.open`, `run.end`.

3. **Do not end a run on a plan.**
   - Why: old django-12125 ended on "Continuing... I'll update `_serialize_path`..." after 54
     turns and no edits, with three to-do items open.
   - Build: covered by (1) when a turn is left. Also consider: a final reply that says what it
     is *about* to do, while the run has made no edit and the list is open, counts as open work.
   - Done when: a test replays that final message and the run is sent back once.

4. **Make "pass" mean the check that was written, run in full.**
   - Why: sphinx-7686 kept re-running a 5-test subset that passed while the full file stayed at
     3 failed. The check rule counts any command that exits 0.
   - Build: a check records the command; a later run counts only if it is that command, or the
     reminder lists the last full-suite result next to the subset.
   - Weak evidence (one case). Do it only if it is cheap.

5. **Ask for the narrowest change and a list of guesses.**
   - Why: kind A, 12 task-runs. The model chose a plausible name, wording, or behaviour the task
     did not fix (pylint's message text, matplotlib's private function, `None` in `numberformat`).
   - Build: a system-prompt line: change only what the issue names, and list what you assumed
     that a test could contradict. This is a request, not a guarantee.
   - Done when: the prompt test asserts the wording. Whether it helps is for the next benchmark.

6. **Do not call a failing test "pre-existing" without showing it.**
   - Why: sympy-11897 (old) dismissed a test the grader says passed before the change.
   - Build: a prompt line, and a reminder fact when a test fails that passed in an earlier run of
     the same session.

Not worth building from this run: the checks did get used (14 of 20 tasks in the first pass, 5 of
8 failures in the clean pass) and they did not change the score. They record what the model checked.
They cannot supply the hidden test.

## Benchmark process: what went wrong and what to do next time

- **Close the network.** Task containers had the internet and some runs copied the upstream fix.
  The runner now uses an internal Docker network and a proxy that allows only the model API.
  Check the proxy: a smoke task showed no network attempts.
- **Run each build at least twice** before reading a difference. One task is inside the noise.
- **Retry a task that never started.** Four first-pass tasks took 10 seconds and cost $0 (no
  session log). The runner throws the Docker error away. Keep it, and rerun those tasks.
- **Grade the official patch for any suspicious failure.** It showed requests-1963 is unwinnable
  here (two tests need the network). Counting it as solved the scores are 12 and 13 of 20.
- **Count both outcomes.** Record the dataset `difficulty` (only 93 of 300 have it) and the derived
  size, as in `swe-bench-by-task.md`, so a result can be read by level.
- **The 20-task sample is small**: roughly plus or minus 20 points. For a score to quote, use a
  larger set (a held-out 30 to 50 Lite tasks, or Verified, which has a difficulty on every task).
- **Costs:** the whole clean pass was $2.56 of model use for both builds ($1.20 old, $1.36 new). Wall time was not measured; I estimated about 6 hours.

## Open questions for tomorrow

- Is the turn cap of 100 in the runner the right size? Five runs hit it. The agent default is 30.
- Should the gate also run when the last test run failed and a turn is left? It does; confirm that
  with a replayed log from sympy-11897.
- Which of the six changes first? The order above is by evidence, and 1 and 2 are the two that the
  traces show most clearly.
