"""Run forge inside a Terminal-Bench task, through Harbor.

Harbor owns the task: it starts the container, hands us the instruction, and
afterwards runs the task's own tests on whatever is left behind. This adapter
only puts forge in the container, runs it once, and reports what it cost. As in
bench/swe/run.py, forge never learns it is being measured (boundary 1).

    MODEL_API_KEY=... PYTHONPATH=bench/tb harbor run -p <tasks> \
        -a forge_agent:ForgeAgent -m muse-ember-1.1 \
        --ak forge_binary=/path/to/static/forge --ak pricing=/path/to/pricing.json

NAIVE: tasks keep the internet access they ask for, so the model could look a
solution up (SWE runs are cut off from it, see bench/swe/egress_proxy.py).
Until that is fenced, read the session log before believing a pass.
NAIVE: no dollar cap; forge has only turn, tool-call and time limits.
"""

import json
import os
import shlex
from pathlib import Path

from harbor.agents.installed.base import BaseInstalledAgent, with_prompt_template
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

BINARY = "/usr/local/bin/forge"
PRICING = "/installed-agent/pricing.json"
# Harbor mounts this from the host, so what lands here survives the container.
LOGS = "/logs/agent"


class ForgeAgent(BaseInstalledAgent):
    def __init__(
        self,
        *args,
        forge_binary: str,
        pricing: str | None = None,
        max_turns: int = 100,
        max_tool_calls: int = 300,
        # The chosen tasks allow 900 s. Forge stops itself first, so its log
        # ends with a reason instead of being cut off mid-line by Harbor.
        time_limit: int = 840,
        **kwargs,
    ):
        super().__init__(*args, **kwargs)
        self.forge_binary = Path(forge_binary)
        self.pricing = Path(pricing) if pricing else None
        self.limits = [
            "--max-turns", str(max_turns),
            "--max-tool-calls", str(max_tool_calls),
            "--time-limit", str(time_limit),
        ]

    @staticmethod
    def name() -> str:
        return "forge"

    def get_version_command(self) -> str:
        return f"{BINARY} --version"

    async def install(self, environment: BaseEnvironment) -> None:
        # forge checks TLS certificates against the system's store, which slim
        # images may not have.
        await self.ensure_system_dependencies(environment, ("ca_certificates",))
        await environment.upload_file(self.forge_binary, BINARY)
        if self.pricing:
            await environment.upload_file(self.pricing, PRICING)
        await self.exec_as_root(environment, f"chmod 755 {BINARY}")

    @with_prompt_template
    async def run(
        self, instruction: str, environment: BaseEnvironment, context: AgentContext
    ) -> None:
        if not self.model_name:
            raise ValueError("pass a model with -m")
        forge = shlex.join(
            [BINARY, "--model", self.model_name, "--dangerously-skip-permissions", *self.limits,
             "--", instruction]
        )
        # A non-zero exit is recorded, not raised: hitting a limit is a result
        # to grade, and the task's tests decide whether the work is done.
        command = (
            f'mkdir -p "$HOME/.forge-agent"; '
            f'[ -f {PRICING} ] && cp {PRICING} "$HOME/.forge-agent/"; '
            f"{forge} > {LOGS}/forge.out 2> {LOGS}/forge.err; "
            f"echo $? > {LOGS}/exit; "
            f'cp -r "$HOME/.forge-agent/sessions" {LOGS}/; '
            f"chmod -R a+rwX {LOGS}"
        )
        # The key goes in this one command's environment, never in its text.
        await self.exec_as_agent(
            environment, command, env={"MODEL_API_KEY": os.environ["MODEL_API_KEY"]}
        )

    def populate_context_post_run(self, context: AgentContext) -> None:
        """Cost, tokens and the stop reason, from forge's own session logs."""
        cost = tokens_in = tokens_out = cached = replies = 0
        unpriced = 0
        stop = None
        # A subagent writes its own log (`<parent>-sub-<n>`) next to the
        # parent's, and its replies cost money too: add up every file.
        for log in sorted((self.logs_dir / "sessions").glob("*.jsonl")):
            for line in log.read_text(encoding="utf-8", errors="replace").splitlines():
                try:
                    event = json.loads(line)
                except ValueError:
                    continue
                if event.get("type") == "usage":
                    replies += 1
                    tokens_in += event.get("inputTokens", 0)
                    tokens_out += event.get("outputTokens", 0)
                    cached += event.get("cacheReadTokens") or 0
                    if event.get("costUsd") is None:
                        unpriced += 1
                    else:
                        cost += event["costUsd"]
                elif event.get("type") == "run.end" and "-sub-" not in log.stem:
                    stop = event.get("reason")
        exit_file = self.logs_dir / "exit"
        context.n_input_tokens = tokens_in
        context.n_output_tokens = tokens_out
        context.n_cache_tokens = cached
        # An unknown price is not a price of zero.
        context.cost_usd = None if unpriced or not replies else cost
        context.metadata = {
            "model_replies": replies,
            "stop": stop,
            "forge_exit": exit_file.read_text().strip() if exit_file.is_file() else None,
        }
