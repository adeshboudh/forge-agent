# SWE-bench: every task, its difficulty, and what passed (clean run)

The 20 Lite tasks of the clean A/B pass (2026-12-18, network closed; scores and method in
`swe-bench-ab.md`, how each failure happened in `swe-bench-failures-clean.md`). Old is `1772e1e`,
new is `8552788`. One run of each build.

## Difficulty: two columns, and why

- **Dataset difficulty** is the `difficulty` field of SWE-bench Lite: a human estimate of how long
  a fix takes. It is filled in for only 93 of the 300 tasks, and for **6 of our 20**. A dash means
  the dataset has no level for that task.
- **Size (derived)** exists so every task has a level. It is **not from the dataset**: it is the
  number of changed lines in the official patch (tests excluded), cut into thirds across all 300 Lite
  tasks: small is 4 lines or fewer, medium is 5 to 9, large is 10 or more. Every Lite patch touches
  one file. Size is a rough proxy. It is not the same as how hard the bug is to find.

## Results

| Task | Dataset difficulty | Size (derived) | Official patch (files, lines) | Target tests | Old | New | Failure kind |
|---|---|---|---|---|---|---|---|
| astropy-12907 | 15 min - 1 hour | small | 1 file, 2 lines | 2 | pass | pass |  |
| django-11283 | — | large | 1 file, 30 lines | 1 | FAIL | FAIL | A |
| django-12125 | <15 min fix | small | 1 file, 2 lines | 2 | FAIL | pass | C (old) |
| django-12983 | — | large | 1 file, 11 lines | 1 | pass | pass |  |
| django-13660 | — | small | 1 file, 4 lines | 2 | pass | pass |  |
| django-14608 | <15 min fix | medium | 1 file, 7 lines | 4 | pass | pass |  |
| django-15347 | — | small | 1 file, 2 lines | 1 | pass | pass |  |
| django-16046 | — | small | 1 file, 2 lines | 1 | FAIL | FAIL | A |
| matplotlib-18869 | — | large | 1 file, 67 lines | 4 | FAIL | FAIL | B (old) / A (new) |
| matplotlib-25079 | — | medium | 1 file, 8 lines | 1 | pass | pass |  |
| requests-1963 | — | medium | 1 file, 5 lines | 7 | FAIL | FAIL | D |
| pylint-7228 | — | large | 1 file, 13 lines | 2 | FAIL | FAIL | A |
| pytest-7490 | 15 min - 1 hour | large | 1 file, 21 lines | 2 | pass | pass |  |
| scikit-learn-13584 | — | small | 1 file, 2 lines | 6 | pass | pass |  |
| sphinx-7686 | — | large | 1 file, 54 lines | 2 | pass | FAIL | B (new) |
| sympy-11897 | — | small | 1 file, 4 lines | 1 | FAIL | FAIL | A |
| sympy-13895 | — | medium | 1 file, 8 lines | 2 | pass | pass |  |
| sympy-16106 | — | large | 1 file, 20 lines | 1 | FAIL | FAIL | A |
| sympy-18698 | 15 min - 1 hour | large | 1 file, 11 lines | 1 | FAIL | pass | A (old) |
| sympy-21612 | 15 min - 1 hour | small | 1 file, 2 lines | 1 | pass | pass |  |

| Size (derived) | Tasks | Old passed | New passed |
|---|---|---|---|
| small | 8 | 5 | 6 |
| medium | 4 | 3 | 3 |
| large | 8 | 3 | 3 |

Failure kinds (details in `swe-bench-failures-clean.md`): **A** the fix differs from what the
hidden test expects, **B** killed at 20 minutes, **C** stopped on a plan with no edits, **D** solved
but scored unresolved by the environment (the official fix fails the same two tests). In the
`requests-1963` row, "FAIL" is the benchmark's verdict; all 7 target tests pass.

## What the table shows, and does not

- **Bigger official patch, lower pass rate:** small 6 of 8 (new) and 5 of 8 (old), medium 3 of 4
  for both, large 3 of 8 for both. Eight or four tasks per row is too few to call this a trend.
- **Small is not easy.** `django-16046` (a 2-line official patch) and `sympy-11897` (4 lines) fail
  in both builds. The work is in finding the right place or the right behaviour, not in the size of
  the edit.
- **Dataset difficulty does not separate them here.** All 6 tasks that have a level pass in the new
  build, and 4 in the old. The two the old build lost are `django-12125` ("under 15 minutes",
  stopped on a plan) and `sympy-18698` ("15 minutes to 1 hour"). Six tasks is too few to read as
  "the new build is better on rated tasks".
- **No level means no data, not easy.** 14 of the 20 tasks have no dataset difficulty.
