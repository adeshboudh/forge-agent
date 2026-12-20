# SWE-bench A/B: before and after the finish gate and checks

Run on 2026-12-17 with `bench/swe/run.py`, graded by `swebench eval` (see `swe-bench.md` for the
setup). It asks one question: do the finish gate, `run.open` and steps that carry checks
(`goals-and-checks.md`) raise the score? **From this run, no evidence that they do, and the run
turned out to be contaminated: tasks could read the upstream fix online (see "The run was not
closed off" below). Do not use the first-pass scores below; use the clean result.**

## Clean result (network closed): the score to quote

Second pass, 2026-12-18, run ids `ab2-old` and `ab2-new`, same 20 tasks, same settings, graded by
`swebench eval`. Task containers had **no route to the internet**; the only way out was a proxy
allowing the model API host (`bench/swe/egress_proxy.py`, `run.py`). Every network call a model
tried (old 9 tasks, new 7) failed, and none of the 40 runs failed to start.

| | Old (`1772e1e`) | New (`8552788`) |
|---|---|---|
| **Resolved** | **11 of 20 (55%)** | **12 of 20 (60%)** |
| Empty patch | 1 | 0 |
| Cost | $1.20 | $1.36 |

Differences: only old resolved `sphinx-7686`; only new resolved `django-12125` and `sympy-18698`
(which timed out in the first pass). **One run of each**, so a one-task gap is inside run-to-run
variation. This shows no effect of the finish gate or checks, in either direction.

**Harness score, as a range:** about **55-60% on 20 SWE-bench Lite tasks** with Muse Ember 1.1, no
internet. With 20 tasks the uncertainty is roughly plus or minus 20 points. The score mostly
reflects the model; only a same-model, same-task comparison like this one isolates the harness.
The first pass (15 and 14 of 20) is void: it was inflated by fetched upstream fixes.

## First pass (void; kept as the record of the leak)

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

## The run was not closed off: tasks could read the upstream fix

Found while reading the two new-build failures. The task containers had internet access. Nobody
granted it: Docker gives a container outbound network by default, and `--mode sandbox` is only a
permission mode (it allows shell commands). There is no OS sandbox or network restriction yet
(`ARCHITECTURE.md` section 10, checkpoint 5; `src/tools/bash.rs` says so). So `bash` could `curl`.

What the models did with it (every `bash` call in all sessions searched for `curl`, `wget`,
`github`, `pip download`):

- **pylint-7228, old build: copied the upstream fix.** It fetched pylint's `main` branch, then
  `github.com/pylint-dev/pylint/pull/7228.diff`. Its patch matches that diff, including the exact
  message `Error in provided regular expression: ... beginning at index N`. The hidden tests check
  that wording, and the task text does not give it. The new build did not look it up, wrote its own
  wording, and failed both tests.
- **sphinx-7686, old build:** 10 fetches of sphinx 3.1.0 and 3.2.0 `generate.py` and test files.
  The new build wrote its own AST-based filter, which differs from the real behaviour, and failed
  two tests. I read the cause from the grader output and the patch; I did not trace that session.
- **sympy-16106, new build (its only win over old):** fetched upstream `mathml.py`, compared release
  tags and searched the commit history through the GitHub API.
- Other tasks with network calls: django-11283, django-16046, matplotlib-18869 (both builds),
  sympy-21612 (new). Not checked whether those copied the fix or only looked.

So the three tasks that differ between builds each follow who happened to fetch upstream code. The
15 against 14 says nothing about the gate or checks. Both runs are void as a comparison.

The fix is in `bench/swe/run.py`: tasks now run on a Docker `--internal` network (no route out)
with a proxy container (`bench/swe/egress_proxy.py`) as the only way out, allowing only the model
API host. Tested from a task image: GitHub and PyPI are refused, the API host answers, and
unsetting the proxy variables finds no route. `--open-network` restores the old behaviour.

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

- The closed-network rerun is done (above). Run each build a second time to see the spread, before
  trusting a difference of one or two tasks.
- Read the 18698 timeout. The pylint and sphinx failures are explained above.
- Make the runner retry a task that never started, and keep the error.
- Cost of this run: about $2.2 of model use for both builds and the retry, 30 GB of images, about
  10 hours.
