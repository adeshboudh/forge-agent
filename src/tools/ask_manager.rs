//! `ask_manager`: how a sub-agent asks the agent that started it a question.
//!
//! The worker cannot be answered live: its manager is inside the `spawn_subagent`
//! call, waiting for the worker to finish. So asking *is* stopping. The tool
//! tells the runtime to end the worker's run (`StopReason::NeedsInput`); the
//! manager gets the question as the result of its call, answers it (or asks
//! the person), and runs the same worker session again with the answer.
//!
//! The stop is code, not a request in a prompt: the runtime ends the run when
//! the call returns the pause marker, whatever the model does next.
//!
//! Only a worker's tool set has it; the main agent asks the person in its reply.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};

/// The key in a call's metadata that makes the runtime end the run.
pub const PAUSE: &str = "pause";

const MAX_QUESTION_CHARS: usize = 1_000;

#[derive(Deserialize, JsonSchema)]
pub struct AskManagerArgs {
    /// One specific question that only the manager can answer: a decision, a
    /// missing fact, or a choice between named options. Not for anything you
    /// can find by reading the code.
    question: String,
}

pub struct AskManager;

impl TypedTool for AskManager {
    type Args = AskManagerArgs;

    fn name(&self) -> &'static str {
        "ask_manager"
    }

    fn description(&self) -> &'static str {
        "Ask the agent that gave you this task one question, when you cannot go on without \
         a decision or a fact that the code does not hold. Your work stops here and is \
         resumed with the answer, so ask once, specifically, and do nothing after calling \
         it. Do not use it to report that you are done, or for what you can find by reading."
    }

    // It changes nothing; it only says something to the manager.
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn validate(&self, args: &AskManagerArgs) -> Result<(), String> {
        let n = args.question.trim().chars().count();
        if n == 0 {
            return Err("the question is empty".into());
        }
        if n > MAX_QUESTION_CHARS {
            return Err(format!("the question is {n} characters; keep it under {MAX_QUESTION_CHARS}"));
        }
        Ok(())
    }

    async fn run(&self, args: AskManagerArgs, _ctx: ToolContext) -> ToolOutcome {
        let mut outcome = ToolOutcome::success(
            "Your question was passed to the manager. This task is paused until it answers.",
        );
        outcome.metadata = Some(json!({ PAUSE: args.question.trim() }));
        outcome
    }
}
