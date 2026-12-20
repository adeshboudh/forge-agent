# SWE-bench: how forge failed, from the traces (clean run, network closed)

Source: the second A/B pass of 2026-12-18 (`ab2-old`, `ab2-new`; scores 11/20 and 12/20, see
`swe-bench-ab.md`). Every failed task in both builds was read from its session log
(`~/swe/runs/ab2-*/<task>/home/sessions/*.jsonl`) and its grader output
(`~/swe/logs/run_evaluation/forge-ab2-*/`). The earlier analysis of the first five tasks is in
`swe-bench-failures.md`. Old is `1772e1e`, new is `8552788` (finish gate, `run.open`, checks).

## Summary

9 tasks failed in the old build and 8 in the new. Across both, each failure is one of five kinds:

| Kind | Old | New | Is it the harness? |
|---|---|---|---|
| **A. Fix behaved differently from the hidden test** (the task text did not decide it) | 6 | 6 | Partly: the model never saw the test it was graded on |
| **B. Out of time** (20 minutes, killed, no answer) | 1 | 1 | Yes: forge has no clock |
| **C. Stopped with a plan instead of a fix** (no edits) | 1 | 0 | Yes: the old build took text as "done" |
| **D. Solved, but scored unresolved by the environment** | 1 | 1 | No: the official fix fails the same tests |
| **E. Out of turns with open work** (not a failure by itself, see below) | 0 | 5 runs ended so | Yes: the finish gate had no turn left to act |

Kind E is not a score loss on its own (two of those runs resolved). It matters because it shows
the finish gate rarely gets to act.

## Task by task

| Task | Old | New | What the trace shows |
|---|---|---|---|
| django-11283 | fail | fail | Both fixed the `IntegrityError` and passed 7 and 14 runs of tests they wrote themselves. The hidden test `test_migrate_with_existing_target_permission` fails in both. Not diagnosed further. |
| django-12125 | **empty patch** | resolved | Old: 54 turns, 0 edits, and the last message was "Continuing the nested-class migration fix: I'll update `_serialize_path` ..." (seq 239, then `run.end`). A plan was taken as the final answer, with 3 to-do items open. |
| django-16046 | fail | fail (turn 100) | Hidden `test_empty` expects `nformat(None, ".") == "None"`. Both builds made `None` return `""`. The official fix leaves `None` alone and only handles the empty string. |
| matplotlib-18869 | **timeout** | fail | Hidden tests call `matplotlib._parse_to_version_info`, a private name the task never mentions. Old spent 97 turns and 1201 s, 9 edits to one file, a 23.6 KB patch, and was killed while "running the relevant tests". New wrote a 17 KB patch with a different API (`_VersionInfo`). |
| requests-1963 | env | env | All 7 target tests pass in both. The two failing tests, `test_pyopenssl_redirect` and `test_stream_timeout`, need the network and fail with an SSL certificate error. **The official fix fails the same two** (I graded it). |
| pylint-7228 | fail | fail (turn 100) | Hidden tests check the exact text `Error in provided regular expression: ... beginning at index N`. The task does not give it. Both wrote their own wording. New also wrote a hybrid exception class and edited 3 files over 16 edits. |
| sphinx-7686 | resolved | **timeout** | New: 93 turns, 1201 s, 10 edits to one file. From turn 48 to the end the full test file stayed at "3 failed, 15 passed", while it kept re-running a 5-test subset that passed. Its last message was "Finalizing ... verifying the patch" (no answer). |
| sympy-11897 | fail | fail (turn 100) | Both edited the shared `fraction()` function and broke `test_latex_issue_4381`, which the grader lists as passing before. The old final message called it a "pre-existing" failure whose expectation "encoded the old inconsistent flipping". The target test `test_latex_Piecewise` still fails. |
| sympy-16106 | fail | fail | Hidden `test_print_IndexedBase` expects `<msub><mi>a</mi><mfenced>...`. Both chose a comma-separated `mrow`. |
| sympy-18698 | fail | resolved | Old broke `sqf_list(x*(x + y))` in `test_factor_terms` while saying it preserved that case. New is the one run where the finish gate fired (turn 88, "you changed files after your last test run") and it resolved. |

## What the harness did wrong

**1. A plan counted as an answer (old, django-12125).** In forge, a reply with no tool call ends the
run. After 54 turns and no edits, the model wrote what it was *about* to do, and forge stopped. The
to-do list had three open items. The finish gate (new build) is built for exactly this. The new
build resolved the same task, though it also ended with three items still open (see 2).

**2. The finish gate had no turn left to act.** The gate only asks when a turn remains. In the new
build, **5 of the 6 runs that finished with open work were on turn 100**, the cap, so the gate could
not ask: django-12125, django-16046, pylint-7228, sympy-11897, sympy-21612. It fired once in 20
tasks (sympy-18698, turn 88). With a hard turn cap, a gate that needs a spare turn is rarely used.
The only warning forge gives is "this is your last turn", which is too late to act on.

**3. Killed at the clock, with no answer and no record.** Two runs hit 20 minutes (exit 124). forge
counts turns and tool calls, not time, so it cannot warn or wrap up. The session has no `run.end`
and no `run.open`, so the open work is not recorded either. The patch at that moment was graded as
it stood.

**4. The checks tested the model's own idea, not the requirement.** The new build wrote checks in
5 of its 8 failed tasks (django-11283: 8 of 9 to-do updates, requests-1963: 7, sphinx-7686: 4,
sympy-16106: 4, django-16046: 3). They passed, and the tasks still failed, because each check was a
test the model wrote from its own reading of the issue. Steps with checks make "done" honest about
what the model checked. They cannot make the model check the right thing. The hidden test is the
only source of that, and it is not visible.

**5. A narrowed test selection can hide a red suite.** sphinx-7686 (new) kept running a subset
that passed while the full file stayed red. forge's check rule counts a command that exits 0 as a
pass, whatever it ran.

**6. "Pre-existing" was asserted, not shown.** In sympy-11897 the model dismissed a failing existing
test as pre-existing. The grader says that test passed before the change. I did not check whether
the model compared against the unmodified tree.

## What is not the harness

- **Kind A (hidden-test details).** The model chose a plausible interface, wording, or output shape
  that the task did not fix: pylint's message text, matplotlib's private function name, sympy's
  MathML structure, whether `None` changes. In the first (open-network) pass, models that fetched
  the upstream fix got these right, which is how that run was inflated. With the network closed,
  this is the model guessing, and forge cannot supply what the task text lacks. It can ask the model
  to stay narrow (change only what the issue names) and to say what it guessed.
- **requests-1963.** Solved. The score counts it as unresolved because two tests that need the
  network fail even with the official fix. Counting it as solved, the old build is 12 of 20 and the
  new build is 13 of 20. I have not applied that correction to the recorded scores.

## What this suggests, in order of how well the traces support it

1. **Reserve turns for the gate, and warn before the last turn.** Evidence: kind E, 5 of 6 runs.
2. **Give forge a clock.** A wall-clock budget with a warning, and a `run.end` and `run.open` written
   on timeout, so a killed run still says what was open. Evidence: both timeouts.
3. **Do not take a text-only reply that states a plan as done** while open items remain. Evidence:
   old django-12125. The gate covers this when a turn is left.
4. **Ask for the narrowest change and a list of guesses.** Evidence: kind A, 12 task-runs. This is
   a prompt change, so it is a request, not a guarantee.
5. **Make a check cite the full target, not a subset.** Evidence: sphinx-7686. Weaker: one case.

## Not done

- Not every kind A task was diagnosed to the line. django-11283 in particular is only known to fail
  one hidden test.
- One run of each build. Several of these tasks could flip on a rerun.
- The 20-task sample is the same one as in `swe-bench-ab.md`; it is small.
