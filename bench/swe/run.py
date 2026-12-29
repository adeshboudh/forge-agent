#!/usr/bin/env python3
"""Run forge on SWE-bench tasks and write a predictions file for the grader.

The runner is outside forge on purpose (boundary 1, the CLI is not the agent):
forge is started as a program, once per task, inside that task's own Docker
image, and told only what a person would type. It never learns it is being
measured. Grading is SWE-bench's own `swebench eval`, not ours (see README.md).

Per task:
  1. start the task's image (repo at /testbed, its Python environment built);
  2. mount the Linux forge binary, a private HOME for forge's session logs, and
     the prompt as a file (no shell quoting, no argv size limit);
  3. run `forge --dangerously-skip-permissions` with a time limit;
  4. take `git diff` of /testbed as the answer;
  5. read cost and stop reason from forge's own session log.

The model key never touches a command line: `docker --env-file` reads it from a
private file, and nothing here prints that file or its values.

NAIVE: tasks run one after another, and the cost cap is checked between tasks,
so one task can overshoot it. A cap inside forge (a token budget) is the real
fix and is not built.
"""

import argparse
import json
import re
import shlex
import shutil
import subprocess
import sys
import time
from pathlib import Path

DATASET = "SWE-bench/SWE-bench_Lite"

PROMPT = """You are working in /testbed, a checkout of the project {repo}. The issue below was reported against it. Resolve it by changing the project's source code.

- Do not edit existing tests: your change will be checked against tests you cannot see.
- Run the project's relevant tests to check your work.
- When you are done, say briefly what you changed and why.

<issue>
{problem}
</issue>
"""

# The task images put their Python environment here (seen in the image, not
# assumed): commands the agent runs must see it, as a person's activated shell would.
ENV_BIN = "/opt/miniconda3/envs/testbed/bin"

IN_CONTAINER = r"""
export PATH={env_bin}:$PATH
timeout {timeout} forge --model {model} --dangerously-skip-permissions --max-turns {turns} --max-tool-calls {calls} --time-limit {budget} "$(cat /run/prompt.txt)" > /root/.forge-agent/forge.out 2> /root/.forge-agent/forge.err
echo $? > /root/.forge-agent/exit
cd /testbed && git add -A >/dev/null 2>&1 && git diff --cached > /root/.forge-agent/patch.diff
# forge ran as root and keeps its session folder private to its user. This
# folder is only logs (the key is in the environment, not a file), and the
# host user must be able to read and later delete it.
chmod -R a+rwX /root/.forge-agent
"""


def image_for(instance_id: str) -> str:
    # `sympy__sympy-20590` -> `sympy_1776_sympy-20590` (seen on the pulled image).
    return f"swebench/sweb.eval.x86_64.{instance_id.replace('__', '_1776_')}:latest"


def load_tasks(ids: list[str] | None, first: int | None) -> list[dict]:
    from datasets import load_dataset

    rows = load_dataset(DATASET, split="test")
    if ids:
        by_id = {r["instance_id"]: r for r in rows}
        missing = [i for i in ids if i not in by_id]
        if missing:
            sys.exit(f"not in {DATASET}: {', '.join(missing)}")
        return [by_id[i] for i in ids]
    return [rows[i] for i in range(first or 1)]


def read_log(home: Path) -> dict:
    """What forge's own session log says: cost, turns, and why it stopped."""
    out = {"cost_usd": 0.0, "model_replies": 0, "stop": None, "priced": True}
    logs = sorted((home / "sessions").glob("*.jsonl"))
    if not logs:
        out["stop"] = "no session log"
        return out
    for line in logs[-1].read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        kind = event.get("type")
        if kind == "usage":
            out["model_replies"] += 1
            cost = event.get("costUsd")
            if cost is None:
                out["priced"] = False
            else:
                out["cost_usd"] += cost
        elif kind == "run.end":
            out["stop"] = event.get("reason")
    return out


NETWORK = "forge-swe-internal"
PROXY = "forge-swe-proxy"
PROXY_PORT = 3128


def start_egress(args, image: str) -> list[str]:
    """Cut task containers off from the internet except `--allow-host`.

    A task must not be able to read the upstream fix (the first A/B did: see
    docs/notes/swe-bench-ab.md). Docker gives containers internet by default,
    so tasks go on an `--internal` network with no route out, and a proxy
    container on both networks is their only way to the model API. Returns the
    extra `docker run` arguments for a task container. Only what this creates
    is removed again by `stop_egress`.
    """
    quiet = dict(check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run(["docker", "network", "create", "--internal", NETWORK], **quiet)
    subprocess.run(["docker", "rm", "-f", PROXY], **quiet)
    allow = [a for h in args.allow_host for a in ("--allow", h)]
    started = subprocess.run(
        ["docker", "run", "-d", "--name", PROXY,
         "-v", f"{Path(__file__).resolve().parent}/egress_proxy.py:/egress_proxy.py:ro",
         image, f"{ENV_BIN}/python", "/egress_proxy.py", *allow, "--port", str(PROXY_PORT)],
        capture_output=True, text=True)
    if started.returncode != 0:
        sys.exit(f"could not start the egress proxy: {started.stderr.strip()[:300]}")
    subprocess.run(["docker", "network", "connect", NETWORK, PROXY], check=True)
    url = f"http://{PROXY}:{PROXY_PORT}"
    return ["--network", NETWORK, "-e", f"HTTPS_PROXY={url}", "-e", f"HTTP_PROXY={url}",
            "-e", f"https_proxy={url}", "-e", f"http_proxy={url}"]


def stop_egress() -> None:
    quiet = dict(check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run(["docker", "rm", "-f", PROXY], **quiet)
    subprocess.run(["docker", "network", "rm", NETWORK], **quiet)


def run_task(task: dict, args, run_dir: Path) -> dict:
    iid = task["instance_id"]
    work = run_dir / iid
    home = work / "home"
    if work.exists():
        shutil.rmtree(work)
    home.mkdir(parents=True)
    if args.pricing and Path(args.pricing).is_file():
        shutil.copy(args.pricing, home / "pricing.json")
    prompt = work / "prompt.txt"
    prompt.write_text(
        PROMPT.format(repo=task["repo"], problem=task["problem_statement"].strip()),
        encoding="utf-8",
    )
    script = IN_CONTAINER.format(
        env_bin=ENV_BIN,
        timeout=args.timeout,
        model=shlex.quote(args.model),
        turns=args.max_turns,
        calls=args.max_tool_calls,
        # Forge stops itself a minute before `timeout` kills it, so the log
        # ends with run.open and run.end instead of nothing.
        budget=max(args.timeout - 60, 1),
    )
    name = f"forge-swe-{args.run_id}-{re.sub(r'[^a-zA-Z0-9_.-]', '-', iid)}"
    command = [
        "docker", "run", "--rm", "--name", name,
        "--env-file", str(args.key_file),
        *args.net_args,
        "--memory", args.memory, "--cpus", str(args.cpus),
        "-v", f"{args.forge}:/usr/local/bin/forge:ro",
        "-v", f"{home.resolve()}:/root/.forge-agent",
        "-v", f"{prompt.resolve()}:/run/prompt.txt:ro",
        "-w", "/testbed",
        image_for(iid), "bash", "-c", script,
    ]
    started = time.time()
    try:
        # Container limit is the agent's limit plus a margin for the diff.
        subprocess.run(command, timeout=args.timeout + 120, check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        subprocess.run(["docker", "rm", "-f", name], check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    patch_file = home / "patch.diff"
    patch = patch_file.read_text(encoding="utf-8", errors="replace") if patch_file.is_file() else ""
    exit_file = home / "exit"
    code = exit_file.read_text().strip() if exit_file.is_file() else "none"
    result = read_log(home)
    result.update(instance_id=iid, seconds=round(time.time() - started),
                  forge_exit=code, patch_bytes=len(patch))
    return {"result": result, "patch": patch}


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--run-id", required=True)
    p.add_argument("--ids", nargs="*", help="instance ids; default: the first --first of the dataset")
    p.add_argument("--first", type=int, default=5)
    p.add_argument("--model", required=True)
    p.add_argument("--forge", type=Path, required=True, help="a Linux forge binary")
    p.add_argument("--key-file", type=Path, required=True, help="a private KEY=value env file; never printed")
    p.add_argument("--pricing", help="forge's pricing.json, so cost is recorded")
    p.add_argument("--max-cost", type=float, default=5.0, help="stop starting tasks past this many dollars")
    p.add_argument("--disk-check", default="/mnt/c", help="a path on the disk the images fill")
    p.add_argument("--min-free-gb", type=float, default=15, help="stop starting tasks below this")
    p.add_argument("--allow-host", action="append", default=None,
                   help="the only host tasks may reach (repeatable); default api.meta.ai")
    p.add_argument("--open-network", action="store_true",
                   help="let tasks reach the whole internet (they can read the upstream fix)")
    p.add_argument("--max-turns", type=int, default=100)
    p.add_argument("--max-tool-calls", type=int, default=300)
    p.add_argument("--timeout", type=int, default=1200, help="seconds per task")
    p.add_argument("--memory", default="3g")
    p.add_argument("--cpus", type=float, default=2)
    p.add_argument("--out", type=Path, default=Path.home() / "swe" / "runs")
    args = p.parse_args()

    if not args.forge.is_file():
        sys.exit(f"no forge binary at {args.forge}")
    if not args.key_file.is_file():
        sys.exit(f"no key file at {args.key_file}")
    run_dir = args.out / args.run_id
    run_dir.mkdir(parents=True, exist_ok=True)
    tasks = load_tasks(args.ids, args.first)
    predictions = run_dir / "predictions.jsonl"
    summary = run_dir / "summary.jsonl"
    args.net_args = []
    if not args.open_network:
        args.allow_host = args.allow_host or ["api.meta.ai"]
        args.net_args = start_egress(args, image_for(tasks[0]["instance_id"]))
    try:
        spent = run_all(tasks, args, run_dir, predictions, summary)
    finally:
        if not args.open_network:
            stop_egress()
    print(f"total ${spent:.4f}; predictions: {predictions}")


def run_all(tasks, args, run_dir, predictions, summary) -> float:
    spent = 0.0
    for task in tasks:
        if spent >= args.max_cost:
            print(f"cap reached (${spent:.2f} of ${args.max_cost:.2f}); not starting {task['instance_id']}")
            break
        free = shutil.disk_usage(args.disk_check).free / 2**30
        if free < args.min_free_gb:
            print(f"only {free:.0f} GB free on {args.disk_check}; not starting {task['instance_id']}")
            break
        print(f"{task['instance_id']} ...", flush=True)
        done = run_task(task, args, run_dir)
        r = done["result"]
        spent += r["cost_usd"]
        with predictions.open("a", encoding="utf-8") as f:
            f.write(json.dumps({
                "instance_id": r["instance_id"],
                "model_name_or_path": f"forge-agent/{args.model}",
                "model_patch": done["patch"],
            }) + "\n")
        with summary.open("a", encoding="utf-8") as f:
            f.write(json.dumps(r) + "\n")
        priced = "" if r["priced"] else " (some replies unpriced)"
        print(f"  stop={r['stop']} forge_exit={r['forge_exit']} replies={r['model_replies']} "
              f"patch={r['patch_bytes']}B cost=${r['cost_usd']:.4f}{priced} {r['seconds']}s", flush=True)
    return spent


if __name__ == "__main__":
    main()
