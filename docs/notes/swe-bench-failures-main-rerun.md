# SWE-bench: why six of the seven failed tasks failed again (fresh build of `main`)

A rerun of the tasks that failed in the clean A/B (`swe-bench-failures-clean.md`), on a fresh build
of `main` (`d6aa47c`, v0.2.1, built in `rust:1-bullseye`). **1 of 7 resolved.** Not an A/B: one
build, one run, the same model (`muse-ember-1.1`) and settings as before (`--mode sandbox`, 100
turns, 300 tool calls, 20 minutes a task, network closed except the model API).

`requests-1963` was left out: all 7 target tests pass there and the official fix fails the same two
environment tests, so rerunning it says nothing. Model cost of the run: $0.62.

## Result

| Task | Clean run (new build) | This run | Forge's stop | Time | Cost | Patch |
|---|---|---|---|---|---|---|
| django-16046 | fail | **resolved** | final response | 727 s | $0.086 | 0.4 KB |
| django-11283 | fail | fail | final response | 538 s | $0.056 | 2.7 KB |
| matplotlib-18869 | fail | fail | final response | 1107 s | $0.118 | 14.5 KB |
| pylint-7228 | fail | fail | final response | 706 s | $0.103 | 8.9 KB |
| sphinx-7686 | fail (killed at 20 min) | fail | final response | 693 s | $0.087 | 9.2 KB |
| sympy-11897 | fail | fail | final response | 756 s | $0.101 | 1.3 KB |
| sympy-16106 | fail | fail | final response | 599 s | $0.070 | 1.2 KB |

The grader (`swebench eval`, 1 worker) found no infrastructure failures, no empty patches, and
**no previously passing test broken** in any task: every failure is in the target tests only. So
none of these patches did harm. They did not produce the behaviour the hidden tests check.

Four runs (matplotlib-18869, pylint-7228, sphinx-7686, sympy-11897) used 100 replies, the turn
limit, though forge's stop reason in each is `final_response`. I did not read the session logs to
see whether open work was left, so I do not claim kind E (out of turns) for them.

## How each one fails

I read each patch against the official fix, the hidden test, and the grader's output. For the two
sympy tasks I also applied forge's patch in the task image and ran the issue's own examples, so the
outputs below are measured.

### Hidden test pins something the issue never says

- **pylint-7228.** The issue is a traceback for `function-rgx=[\p{Han}...]`. Forge fixed it: the
  run now exits with `SystemExit` and a usage error, no traceback. The hidden tests also check the
  text: `Error in provided regular expression: <pattern> beginning at index 1: bad escape \p`.
  Forge's message is `Invalid regex '<pattern>': bad escape \p at position 1`. The wording is
  nowhere in the issue. Not reachable.
- **matplotlib-18869.** The issue asks for an easily comparable version tuple. The tests call
  `matplotlib._parse_to_version_info(version_str)`, a private function the issue does not name.
  Forge exposed `__version_info__` through its own design (`_api.VersionInfo`) and the tests fail
  at the call. Forge also changed `version_scheme` and added a broad `except Exception` that the
  issue did not ask for. Not reachable by the issue alone.
- **sympy-11897.** The issue lists two examples where latex differs from pprint. Forge fixed both:
  `latex(exp(-x)*log(x))` is now `e^{- x} \log{\left (x \right )}` and `latex(1/(p+q)/2)` is now
  `\frac{1}{2 \left(p + q\right)}`. The hidden test `test_latex_Piecewise` expects
  `A \left(\begin{cases}...\right)`, brackets round a Piecewise inside a product. The issue does not
  mention Piecewise, and forge's output is `A \begin{cases} ... \end{cases}`. The official patch is
  about `_needs_mul_brackets`, not about either example. Not reachable.

### Fixed a different thing than upstream, where the issue is silent

- **django-11283.** The issue is an `IntegrityError` when the target permission already exists.
  Upstream catches the error and prints a warning telling the person to audit permissions. Forge
  merged the duplicates (moved user and group assignments, then deleted the duplicate permission)
  and printed nothing. The test asserts `'A problem arose migrating proxy model permissions'` in
  stdout. The warning was not requested, but forge's choice also **deletes rows silently**, which is
  a riskier default than a warning.

### Forge is more at fault

- **sympy-16106.** The issue is a `TypeError` from `mathml(IndexedBase(a)[b])`. Forge made the crash
  go away with `_print_Indexed = _print_Symbol`, so the output is `<mi>a[b]</mi>` (presentation) and
  `<ci>a[b]</ci>` (content): a flat name with the subscript lost. The test wants
  `<msub><mi>a</mi><mi>b</mi></msub>`. "No error" was taken as "fixed". The result is not the
  structure MathML has for a subscript.
- **sphinx-7686.** The issue is that `members` lists imported names when
  `autosummary_imported_members` is false. Forge wrote about 100 lines of AST analysis of the
  module's source, and also dropped names the import system supplies (`__builtins__`, `__file__`,
  `__package__`, ...). The official fix drops only imported members and keeps those. The tests list
  them and fail: `'_quux' != '__builtins__'`, "right contains 6 more items, first extra item:
  `__file__`". The issue did not ask for the dunder filtering.

## What the six have in common

- **Size.** Against the official patches (`swe-bench-by-task.md`: 30, 67, 13, 54 lines for
  django-11283, matplotlib-18869, pylint-7228, sphinx-7686), forge's patches on four tasks are
  several times larger: 14.5 KB, 8.9 KB, 9.2 KB, and a doc file on top for matplotlib. The one task
  that passed was the smallest patch, 434 bytes. Extra behaviour is where the mismatches come from.
  This is a correlation over seven tasks, not a measured cause.
- **"The error is gone" is not "the behaviour is right".** `sympy-16106` is the clear case: no crash,
  wrong shape. The model had no test to check the shape against, only the issue text.
- **Three of six are not reachable from the issue.** pylint wording, matplotlib's private name, and
  sympy-11897's Piecewise test. A model cannot be blamed for those; they cap what any solver can
  score on Lite.

## Noise: this run differs from the last in ways the harness did not change

The model and loop are not deterministic, so compare with care:

- `django-16046` failed in both earlier builds and resolved here with a 434-byte patch.
- `sphinx-7686` was killed at 20 minutes in the clean run; here it finished in 693 s and still fails,
  on different grounds (kind A, not B).
- `sympy-16106` was a comma-separated `mrow` before and is a flat `<mi>` now: a different wrong
  answer.
- `sympy-11897`: the clean run's patch broke `test_latex_issue_4381`; this run's patch has no
  grader-listed regression, and it also edits `sympy/simplify/radsimp.py`, a shared simplification
  file, which I did not examine further.

One resolve out of seven is inside that noise. Do not read it as the build improving.

## Hypotheses for the agent, not built

Labelled as hypotheses because each rests on one or two tasks:

1. **Check the shape of the output against the issue's example, not only that the error stopped**
   (`sympy-16106`). Candidate: ask in the prompt, or a check at the finish gate, to print the
   issue's example before and after.
2. **Stay inside what the issue asks** (`sphinx-7686`, `django-11283`). Candidate: say "do not change
   behaviour the issue does not mention" in the task prompt, and have the final message name any
   behaviour added beyond it.
3. **Say when the issue leaves a choice open** (`pylint-7228`, `django-11283`). A final message that
   names the choice and the alternative would not raise the score, but it is what a person reviewing
   the patch needs.

## Where the data is

- Build: `~/swe/bin/forge-main`, from `~/swe/src-main` at `d6aa47c`.
- Run: `~/swe/runs/main-failed/` (`predictions.jsonl`, per-task `home/sessions/*.jsonl`), log
  `~/swe/main-failed.log`.
- Grading: `~/swe/grade-main-failed.log`, report `~/swe/forge-agent__muse-ember-1.1.forge-main-failed.json`,
  per-task output in `~/swe/logs/run_evaluation/forge-main-failed/`.
- Diagnosis scripts: `~/swe/show.py` (patch, test, issue per task) and `~/swe/diag/` (forge's
  sympy patches applied in the task images).
- The grading command takes one `-i` per task id: `swebench eval SWE-bench/SWE-bench_Lite -p <predictions> -i <id> -i <id> ... -j 1 --run-id <name>`.
  `swe-bench.md` writes it as `-i <id> ...`, which fails with "unexpected extra argument(s)".
