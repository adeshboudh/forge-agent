#!/usr/bin/env bash
# Run forge on Terminal-Bench tasks: bench/tb/run.sh <job-name> <task>...
#
# Run inside WSL or Linux. Expects, under $HOME:
#   tb/env (Harbor), tb/data/terminal-bench-2-1 (tasks), tb/bin/forge-main (a
#   static Linux forge), swe/key.env (MODEL_API_KEY=..., never printed) and
#   swe/pricing.json (so cost is recorded).
set -euo pipefail

job=$1
shift
include=()
for task in "$@"; do include+=(-i "*$task"); done

set -a
. "$HOME/swe/key.env"
set +a
# Docker Desktop's credential helper fails from WSL; the task images are public.
[ -f "$HOME/tb/docker/config.json" ] && export DOCKER_CONFIG="$HOME/tb/docker"
export PYTHONPATH="$(cd "$(dirname "$0")" && pwd)" PYTHONDONTWRITEBYTECODE=1

"$HOME/tb/env/bin/harbor" run -p "$HOME/tb/data/terminal-bench-2-1" "${include[@]}" \
  -a forge_agent:ForgeAgent -m muse-ember-1.1 \
  --ak "forge_binary=$HOME/tb/bin/forge-main" --ak "pricing=$HOME/swe/pricing.json" \
  -n 1 -o "$HOME/tb/jobs" --job-name "$job" -y
