# SWE-bench: running forge against it

First run: 2026-12-17. Runner: `bench/swe/run.py`. Grader: SWE-bench's own.

## Result (a pipeline check, not a score)

Model `meta/muse-ember-1.1`, SWE-bench Lite, five sympy tasks, one at a time.
**2 of 5 resolved**, model cost **$0.27** in total (prices from `pricing.json`).

| Task | Result | Model replies | Patch | Cost |
|---|---|---|---|---|
| `sympy__sympy-20590` | resolved | 60 | 476 B | $0.028 |
| `sympy__sympy-12419` | resolved | 57 | 1,202 B | $0.025 |
| `sympy__sympy-11400` | unresolved | 93 | 3,394 B | $0.091 |
| `sympy__sympy-11897` | unresolved | 100 | 4,771 B | $0.108 |
| `sympy__sympy-12171` | unresolved | 45 | 788 B | $0.018 |

No empty patches, infrastructure failures or errors. `sympy__sympy-11897` used
all 100 turns; forge's last-turn reminder made it answer rather than stop
mid-edit.

**Do not read a pass rate into this.** Five tasks from one repo say the
pipeline works. They do not say how good the agent is, and they cannot be
compared with leaderboard numbers (which use a fixed dataset, usually Verified's
500 tasks, and a stated scaffold). The three failures are read closely in
[swe-bench-failures.md](swe-bench-failures.md): three different causes, none of
them the harness.

## Latest score (20 Lite tasks, network closed)

**11 of 20 (old build) and 12 of 20 (new build)**, about 55-60%, Muse Ember 1.1, one run each.
Details, the internet leak that voided the first A/B, and caveats: `swe-bench-ab.md`.

## How it runs

- **Runner is outside forge** (boundary 1). It starts forge as a program, once
  per task, inside that task's own Docker image (repo at `/testbed`, Python
  environment built), and gives it a prompt file: the issue text plus "don't
  edit existing tests; run the relevant tests".
- **`forge --mode sandbox`** (now `--dangerously-skip-permissions`), up to 100 turns and 300 tool calls, 20 minutes per
  task. `sandbox` is a permission mode for disposable machines: edits and
  commands are allowed without asking, destructive actions still ask (which
  unattended means refused). Without it a run with nobody at a terminal cannot
  run a command, because commands always ask. The container is the sandbox.
- **The answer is `git diff`** of `/testbed` after forge exits, written to
  `predictions.jsonl` (`instance_id`, `model_name_or_path`, `model_patch`).
- **Cost and stop reason** come from forge's own session log, not from the
  runner's guess. The $5 cap is checked between tasks, so one task can overshoot.
- **The key** reaches the container through `docker --env-file` from a private
  file (`~/swe/key.env`, mode 600). It is never on a command line, in a log or
  on screen, and the runner never prints it.
- **Grading** is `swebench eval SWE-bench/SWE-bench_Lite -p <predictions> -i <id>
  ... -j 1 --run-id <name>`, with 1 worker because Docker here has about 7.5 GB.

A forge binary for the containers is built inside `rust:1-bullseye` (glibc
2.31): one built on this machine's Ubuntu (glibc 2.43) will not start in the
task images (Ubuntu 22.04, glibc 2.35).

## Rerun

In Ubuntu (WSL) with Docker Desktop's WSL integration on for it:

```
. ~/swe/env/bin/activate
python bench/swe/run.py --run-id NAME --ids sympy__sympy-20590 ... \
  --model muse-ember-1.1 --forge ~/swe/bin/forge --key-file ~/swe/key.env \
  --pricing <path to pricing.json> --max-cost 5
swebench eval SWE-bench/SWE-bench_Lite -p ~/swe/runs/NAME/predictions.jsonl \
  -i <the same ids> -j 1 --run-id forge-NAME
```

`swebench` and Python 3.14 live in `~/swe/env` (made with a standalone `uv`,
because Ubuntu's Python here has no `venv`/`pip`).

## What this does not tell us, and what was learned the hard way

- **Disk.** Each task image is about 4 GB. The first attempt filled the C: drive
  (466 GB, 0 free), which stopped WSL and Docker Desktop and corrupted one test
  binary mid-write. Check free space before a bigger run; Docker's disk file
  never shrinks by itself. Choosing tasks from one repo shares image layers.
- **Docker Desktop restart** drops the WSL integration for a distro until it is
  switched on again in Settings → Resources → WSL integration.
- **Forge runs as root in the container**, so its session folder is private to
  root. The script opens the folder (`chmod -R a+rwX`) at the end so the host
  user can read and delete it; it holds logs only, never the key.
- **NAIVE:** tasks run one at a time; no resume of a half-finished run; no
  retry of a transient provider error; the cost cap is not inside forge (a
  token budget there would be the real fix).
- **Not yet done:** Verified (500 tasks), a repeat run to see run-to-run noise
  (a model and a loop are not deterministic), and reading the failures.
