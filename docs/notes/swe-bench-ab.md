# SWE-bench A/B: before and after the finish gate and checks

Run on 2026-12-17 with `bench/swe/run.py`, graded by `swebench eval` (see `swe-bench.md` for the
setup). It asks one question: do the finish gate, `run.open` and steps that carry checks
(`goals-and-checks.md`) raise the score? **From this run, no evidence that they do.**

## What was compared

- **Old**: forge at `1772e1e`, before the finish gate. **New**: forge at `8552788`, with the gate,
  `run.open`, checks on `todo_write` items, and the system prompt asking for a failing check first.
- Same model (`muse-ember-1.1`), `--mode sandbox`, 100 turns, 300 tool calls, 20 minutes per task,
  no cost cap, one task at a time.
- 20 Lite tasks: every 15th instance id (sorted) of the 300. Across astropy, django, matplotlib,
  requests, pylint, pytest, scikit-learn, sphinx and sympy.
- **One run of each.** The old build was not run twice, so run-to-run variation is not measured.

## Result

| | Old | New |
|---|---|---|
| Resolved | **15 of 20** | **14 of 20** |
| Cost | $1.10 | $1.11 |
| Agent time | about 173 min | about 167 min |
| Tasks that broke previously passing tests | 2 (django-13660, requests-1963) | the same 2 |

Tasks that differ:

| Task | Old | New |
|---|---|---|
| sympy-16106 | fail | resolved |
| pylint-7228 | resolved | fail (2 target tests still failing) |
| sphinx-7686 | resolved | fail (2 target tests still failing) |

Both fail: django-13660, requests-1963, sympy-11897. `sympy-18698`: old failed; new hit the
20-minute limit (exit 124) with no patch.

One win and two losses on 20 tasks is inside what one rerun could change. Read it as "no
difference shown", not as "the new build is worse".

## A mistake in the first pass, and how it was corrected

The first old run showed 11 resolved, with 4 "empty patches". Those four (pylint-7228, pytest-7490,
scikit-learn-13584, sphinx-7686) took 10 seconds, cost $0 and have no session log: forge never
started in the container. That is a failure of the harness, not of forge, and it ran right after
WSL stopped answering for a while. The runner throws the Docker error away, so the cause is not
known. I reran those four with the old build in a separate run (`ab-old-retry`): all four
resolved, cost $0.175. The table above includes them. **The runner should record why a container
failed**, and a task with no session log should be retried by the runner itself.

## What the new build actually did

- `todo_write` items carried a check in **14 of 20** tasks. The old build had no such field.
- The finish gate sent the model back **once** in 20 tasks. `run.open` was written twice. So the
  mechanism was barely exercised; it cannot explain a score change either way.
- Two of the three losing-or-failing new runs wrote much larger patches than the old build did on
  the same task (about 8 KB against 2 to 3 KB for pylint-7228 and sphinx-7686). Not investigated.

## What this does not tell us

- Whether the finish gate helps. It fired once.
- Whether checks help. They were used, but nothing here separates "wrote a check" from "did better".
- False "done" claims were **not counted**. They need reading each final message against its
  grader result, which was not done.
- Previously-passing tests broken was read from the grader reports only, not cross-checked.

## Next

- Run each build at least twice on the same 20 tasks to see the spread, before trusting any
  difference of one or two tasks.
- Read the two new-build failures (pylint-7228, sphinx-7686) and the 18698 timeout, since they are
  the only evidence of harm.
- Make the runner retry a task that never started, and keep the error.
- Cost of this run: about $2.2 of model use for both builds and the retry, 30 GB of images, about
  10 hours.
