//! `stop_task`: end a background task of this session (`tasks`).

use schemars::JsonSchema;
use serde::Deserialize;

use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use crate::tasks::{State, Tasks};

#[derive(Deserialize, JsonSchema)]
pub struct StopTaskArgs {
    /// The id `bash` gave for it, such as `t1`.
    task: String,
}

pub struct StopTask(pub Tasks);

impl TypedTool for StopTask {
    type Args = StopTaskArgs;

    fn name(&self) -> &'static str {
        "stop_task"
    }

    fn description(&self) -> &'static str {
        "Stop a command you started in the background. Stop a server when you no longer need it."
    }

    /// Asks nobody: it reaches only what this session itself started.
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    async fn run(&self, args: StopTaskArgs, _ctx: ToolContext) -> ToolOutcome {
        match self.0.stop(args.task.trim()).await {
            Ok(task) => ToolOutcome::success(match &task.state {
                State::Ended(end) if !end.stopped => format!("{} had already ended: {}", task.id, end.words()),
                State::Lost => format!("{} was already gone", task.id),
                _ => format!("{} is stopped. Its output stays in {}", task.id, task.log().display()),
            }),
            Err(why) => ToolOutcome::fail(why),
        }
    }
}
