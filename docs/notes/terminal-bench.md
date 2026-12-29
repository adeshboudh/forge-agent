# Terminal-Bench 2.1: first runs of forge (2026-12-22)

## Setup

- Terminal-Bench 2.1 through Harbor 0.31.0, in WSL Ubuntu, one trial at a time.
- Model: `muse-ember-1.1` (Meta Model API).
- forge: static musl build of `main` at `247d286`, **before** the retry fix (PR #21).
- Adapter: `bench/tb/forge_agent.py`. Run script: `bench/tb/run.sh <job> <task>...`.
- Limits per trial: 100 turns, 300 tool calls, 840 s.

## Checking the tasks first

Each task was run with its reference solution before forge saw it. Five scored
1.0. `build-cython-ext` scored 0 even then (the library's own test
`test_constructed_space_curve` fails), so it was left out.

## Result: 14 of 15, $0.268

| Task | Passed | Time per trial |
|---|---|---|
| `fix-git` | 2/3 | 31–42 s |
| `log-summary-date-ranges` | 3/3 | ~26 s |
| `kv-store-grpc` | 3/3 | 3–4 min |
| `regex-log` | 3/3 | 2.5–5 min |
| `cancel-async-tasks` | 3/3 | 5–8.5 min |

The failure: in the third `fix-git` trial one model request hung for 600 s and
ended with "error decoding response body". forge did not retry then. See
`retries.md`.

## What this does not show

- **It is not a Terminal-Bench score.** 5 of 89 tasks, chosen to fit a laptop.
- **No comparison.** No other agent has run these tasks on this model, so the
  result does not separate the harness from the model.
- **No network fence and no dollar cap.** No network-looking calls were seen in
  the session logs, but nothing prevented them.
- The retry fix has not been run here.

## Seen in passing, not investigated

- In the first `fix-git` run, 8 of 21 tool calls were `todo_write`, some with
  meaningless arguments that were accepted as `ok`.
- `bench/swe/run.py` reads only one session log, so it can undercount what
  subagents cost. The Terminal-Bench adapter adds up every log.

## Running it

WSL needs `~/tb/env` (Harbor), `~/tb/data/terminal-bench-2-1`,
`~/tb/bin/forge-main`, `~/swe/key.env` and `~/swe/pricing.json`.

Docker Desktop's credential helper fails from WSL, so `run.sh` uses
`~/tb/docker/config.json` containing `{}` when it exists.
