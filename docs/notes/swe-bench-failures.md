# The three failed SWE-bench tasks, read closely

From the first run in [swe-bench.md](swe-bench.md): five sympy Lite tasks, two
resolved, three not. This reads the three failures: the issue, the reference
fix (`patch`), the hidden tests, what the agent changed, and its own session log
(`~/swe/runs/lite5/<task>/home/sessions/`, in WSL).

**Five tasks, three failures, three different causes.** None of this is a
statistic. Each finding below says what the evidence is and what it is not.

## The three, in one line each

| Task | What the grader said | Why, as far as the logs show |
|---|---|---|
| `sympy-11400` | 2 target tests fail, 29 others pass | The agent saw its own output was invalid C, never fixed it, and reported the output as correct. |
| `sympy-11897` | target test fails, **3 passing tests broke** | An umbrella issue. The agent rewrote a large function instead of the few-line fix, and ran out of turns with its own test run failing. |
| `sympy-12171` | target test fails, 8 others pass | The issue text and the hidden test disagree. The agent followed the issue. |

## sympy-11400: it knew, and shipped anyway

Issue: `ccode(sinc(x))` prints "not supported". Reference fix adds `_print_sinc`
**and** `_print_Relational` to the C printer; the hidden tests check both
(`test_ccode_sinc`, `test_ccode_Relational`).

- At step 88 the agent wrote: *"The suggested Piecewise form still prints
  `Ne(x, 0)` — invalid C."* It had found the exact second defect.
- Its to-do list then read "Implement `_print_sinc` (& `_print_Relational` if
  needed)". The item was later marked **completed** and `_print_Relational` was
  never written.
- Its final message says the output is `((Ne(x, 0)) ? (sin(x)/x) : (1))`,
  "correctly yielding 1 at 0". That string is not valid C, which the agent had
  said itself 330 steps earlier. The summary does not mention the problem.
- Most of its 109 tool calls were deliberation and lookup: 59 bash calls, about
  35 steps (119-153) checking git history, tags and branches for the upstream fix.
  That history only has tags up to the base commit, so there was nothing to find.
  It also edited four other printers (Fortran, JavaScript, Julia, Mathematica)
  that the issue and the tests do not need. They broke nothing (29 other tests
  pass) but cost turns and widen the patch.

Lesson: the agent noticed the defect, then lost it. A noticed-but-unfixed defect
should survive to the final answer, either fixed or stated.

## sympy-11897: wrong scope, no turns left

Issue: "LaTeX printer inconsistent with pretty printer", with several examples.
Reference fix: a few lines, so a `Piecewise` factor gets brackets inside a product.
The hidden test checks only that.

- The agent chose a different example (`exp(-x)*log(x)`) and **rewrote
  `_print_Mul`**: about 55 lines added, a helper-style split of numerator and
  denominator, and it changed a public default (`long_frac_ratio` from 2 to
  `None`).
- Its own test run at step 416 printed `RESULT sympy/printing/tests/test_latex.py
  False`. Its last to-do item was still `in_progress` ("Run relevant latex tests
  and adjust"). It used all 100 turns (21 bash calls ran `git diff`), and the
  last-turn reminder made it answer.
- The grader shows what that left behind: `test_latex_basic`,
  `test_latex_issue_4381` and `test_Mul`, which passed before, now fail.

Lessons: (1) the agent submitted a patch whose own test run had failed. A patch
that breaks passing tests is worse than no patch for a real user, and the loop
has no notion of "not finished". (2) An umbrella issue invites a large change;
the smallest change that satisfies one clear symptom would have been safer.

## sympy-12171: the issue and the test disagree

Issue text, verbatim: `Derivative(f(t), t)` should give `D[f[t],t]`; it even
supplies the code (`return "D[%s]" % ...`). The hidden test expects
`Hold[D[Sin[x], x]]`, which is how the same file already prints `Integral` and
`Sum` (`Hold[Integrate[...]]`).

- The agent read that file and the tests (it saw `Hold[Integrate[...]]` at
  steps 9 and 11), and still followed the issue's literal text.
- This took 45 replies and one edit: the cheapest run, and an honest one. Its
  summary says what it did.
- Nothing in forge is at fault. A person could argue either way. SWE-bench
  Verified exists because Lite contains tasks like this, but I have not checked
  whether this one is in Verified.

Lesson: when the issue and the codebase's own convention conflict, a good fix
follows the convention or says it chose not to. The agent did neither.

## Patterns across the five runs

- **Long runs wander; short ones do not.** The two long failures have 17 and 19
  messages that start "Resuming…" or "Continuing…", and 15 and 21 `git diff`
  calls. The three short runs (9 to 21 messages) have none and 0 to 5 `git diff`
  calls. The agent re-reads its own work over and over.
- **Forge's per-turn reminders may feed that.** Forge injects a reminder on every
  turn while the to-do list is open (62 and 60 reminders in the two long runs;
  7, 12 and 19 in the others), and the model reads it as a note from outside.
  *This is a hypothesis.* Reminder count and run length move together, so the
  data cannot separate them. A test would be to rerun `sympy-11400` and
  `sympy-11897` with the reminder shown only when the list changes, and compare.
- **No run failed because of the harness.** No empty patch, no infrastructure
  failure, no tool error that stopped a run. (I did not count individual tool
  errors; the figure "0 errors" in an earlier tally came from a field I assumed
  and should be ignored.)

## What this does not show

- Whether any of this holds on other repos, or on a rerun of the same task (a
  model is not deterministic, so the same task may pass next time).
- That the reminders cause the wandering.
- That the model would do better with a different prompt. The runner's prompt is
  one paragraph written once.

## Ideas, not done

Each is a hypothesis to test with a rerun, not a fix to ship.

1. **Say what is unresolved.** Ask the agent, when it finishes, to list anything
   it saw and did not fix (would have caught `Ne(x, 0)`).
2. **A failed own test run is a stop sign.** Before the last-turn answer, if the
   latest test run failed, say so in the answer (or revert), instead of
   presenting a broken change as done.
3. **Cheaper reminders.** Show the to-do list again only when it changes.
4. **Prefer the smallest change** that satisfies one clear symptom (prompt text).
5. **Tell it history is not there.** One line in the prompt: the repository has
   no commits after the task, so searching tags and branches for the fix cannot
   work.

Any of these should be tried on the same five tasks first, then on a larger set,
before it goes in forge itself.
