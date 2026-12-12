//! One tool call, in the order of ARCHITECTURE.md section 8.2:
//! lookup, validate, permit, execute, truncate. The runtime records the result.
//!
//! Every path out of here produces a `ToolOutcome`. Providers reject a history
//! with an unanswered call, and the model learns from a failure it can read.

use super::registry::ToolRegistry;
use super::tool::{ToolContext, ToolOutcome, truncate};
use crate::providers::provider::ModelToolCall;
use crate::security::permissions::{PermissionDecision, decide};

/// Room above the limit for a tool's own notice and continuation hint.
const NOTICE_ALLOWANCE: usize = 1024;

pub async fn dispatch(
    registry: &ToolRegistry,
    call: &ModelToolCall,
    ctx: ToolContext,
) -> ToolOutcome {
    if ctx.cancel.is_cancelled() {
        return ToolOutcome::fail("cancelled before it ran");
    }
    let Some(tool) = registry.get(&call.name) else {
        return ToolOutcome::fail(format!(
            "Unknown tool \"{}\". Available tools: {}",
            call.name,
            registry.names().join(", ")
        ));
    };
    let risk = tool.risk();
    let invocation = match tool.prepare(call.args.clone()) {
        Ok(invocation) => invocation,
        Err(error) => return ToolOutcome::fail(error),
    };
    match decide(risk) {
        PermissionDecision::Allow => {}
        // NAIVE: nobody can be asked yet, so asking means refusing.
        PermissionDecision::Ask { reason } | PermissionDecision::Deny { reason } => {
            return ToolOutcome::fail(format!("Permission denied: {reason}"));
        }
    }

    let cancel = ctx.cancel.clone();
    let limit = ctx.max_output_bytes.saturating_add(NOTICE_ALLOWANCE);
    let mut outcome = tokio::select! {
        // Finished work wins over a cancellation that arrives with it.
        biased;
        outcome = invocation.execute(ctx) => outcome,
        () = cancel.cancelled() => ToolOutcome::fail("cancelled while running"),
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
