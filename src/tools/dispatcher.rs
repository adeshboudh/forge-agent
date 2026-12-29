//! One tool call, in the order of ARCHITECTURE.md section 8.2: lookup,
//! validate, permit, execute, truncate.
//!
//! It is two functions because approval sits between them: the runtime records
//! the question, waits for the answer and only then calls `execute`.
//!
//! Every failure becomes a `ToolOutcome`. Providers reject a history with an
//! unanswered call, and the model learns from a failure it can read.

use super::registry::ToolRegistry;
use super::tool::{Invocation, Judgement, ToolContext, ToolOutcome, ToolRisk, truncate};
use crate::providers::provider::ModelToolCall;
use crate::security::permissions::{PermissionDecision, PermissionMode, decide};

/// Room above the limit for a tool's own notice and continuation hint.
const NOTICE_ALLOWANCE: usize = 1024;

/// A call that exists and has valid arguments. Nothing has run.
pub struct Checked {
    invocation: Box<dyn Invocation>,
    risk: ToolRisk,
    pub decision: PermissionDecision,
}

pub fn check(
    registry: &ToolRegistry,
    mode: PermissionMode,
    call: &ModelToolCall,
) -> Result<Checked, ToolOutcome> {
    let Some(tool) = registry.get(&call.name) else {
        return Err(ToolOutcome::fail(format!(
            "Unknown tool \"{}\". Available tools: {}",
            call.name,
            registry.names().join(", ")
        )));
    };
    let declared = Judgement {
        risk: tool.risk(),
        why: None,
    };
    let invocation = tool.prepare(call.args.clone()).map_err(ToolOutcome::fail)?;
    // The tool says how risky the call is; only `decide` says what follows.
    let Judgement { risk, why } = invocation.judge().unwrap_or(declared);
    let mut decision = decide(mode, risk);
    if let (PermissionDecision::Ask { reason }, Some(why)) = (&mut decision, why) {
        *reason = why.to_owned();
    }
    Ok(Checked {
        invocation,
        risk,
        decision,
    })
}

impl Checked {
    pub fn risk(&self) -> ToolRisk {
        self.risk
    }

    /// See `Invocation::announce`.
    pub fn announce(&self, call_id: &str) -> Option<crate::agent::events::EventPayload> {
        self.invocation.announce(call_id)
    }
}

pub async fn execute(checked: Checked, ctx: ToolContext) -> ToolOutcome {
    if ctx.cancel.is_cancelled() {
        return ToolOutcome::fail("cancelled before it ran");
    }
    let cancel = ctx.cancel.clone();
    let limit = ctx.max_output_bytes.saturating_add(NOTICE_ALLOWANCE);
    let running = checked.invocation.execute(ctx);
    let mut outcome = if checked.risk == ToolRisk::ReadOnly {
        tokio::select! {
            // Finished work wins over a cancellation that arrives with it.
            biased;
            outcome = running => outcome,
            () = cancel.cancelled() => ToolOutcome::fail("cancelled while running"),
        }
    } else {
        // Abandoning a write would report "cancelled" while it still happened.
        // These tools watch the token themselves and report what they did.
        running.await
    };

    // Backstop for tools that forget to bound themselves.
    for text in [&mut outcome.output, &mut outcome.error]
        .into_iter()
        .flatten()
    {
        let (bounded, cut) = truncate(text, limit);
        if cut {
            *text = bounded;
            let metadata = outcome
                .metadata
                .get_or_insert_with(|| serde_json::json!({}));
            metadata["truncated"] = true.into();
        }
    }
    outcome
}
