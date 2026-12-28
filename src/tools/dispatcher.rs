//! One tool call, in the order of ARCHITECTURE.md section 8.2: lookup,
//! validate, permit, execute, truncate.
//!
//! It is two functions because approval sits between them: the runtime records
//! the question, waits for the answer and only then calls `execute`.
//!
//! Every failure becomes a `ToolOutcome`. Providers reject a history with an
//! unanswered call, and the model learns from a failure it can read.

use super::registry::ToolRegistry;
use super::tool::{Invocation, ToolContext, ToolOutcome, ToolRisk, truncate};
use crate::providers::provider::ModelToolCall;
use crate::security::commands::CommandRules;
use crate::security::confine::Confine;
use crate::security::permissions::{PermissionDecision, PermissionMode, decide};

/// Room above the limit for a tool's own notice and continuation hint.
const NOTICE_ALLOWANCE: usize = 1024;

/// A call that exists and has valid arguments. Nothing has run.
pub struct Checked {
    invocation: Box<dyn Invocation>,
    risk: ToolRisk,
    unconfined: bool,
    pub decision: PermissionDecision,
}

/// `confine`: set when the person has commands confined.
pub fn check(
    registry: &ToolRegistry,
    mode: PermissionMode,
    rules: &CommandRules,
    confine: Option<&Confine>,
    call: &ModelToolCall,
) -> Result<Checked, ToolOutcome> {
    let Some(tool) = registry.get(&call.name) else {
        return Err(ToolOutcome::fail(format!(
            "Unknown tool \"{}\". Available tools: {}",
            call.name,
            registry.names().join(", ")
        )));
    };
    let risk = tool.risk();
    let invocation = tool.prepare(call.args.clone()).map_err(ToolOutcome::fail)?;
    let mut decision = decide(mode, risk);
    let mut unconfined = false;
    if let Some(command) = invocation.command() {
        // Only a question can become a yes here, so `plan` still refuses. The
        // person's own rules come after, and can make it a question again.
        if let Some(confine) = confine
            && matches!(decision, PermissionDecision::Ask { .. })
        {
            decision = if confine.runs_unasked(command) {
                PermissionDecision::Allow
            } else {
                PermissionDecision::Ask {
                    reason: "confined to what your settings allow".into(),
                }
            };
        }
        decision = rules.tighten(decision, command);
        // Last, so nothing softens it: leaving is a question in every mode that
        // does not refuse outright, `sandbox` included. Forge writes the
        // warning; the model's own reason shows below it, with the arguments.
        unconfined = confine.is_some() && invocation.unconfined().is_some();
        if unconfined && !matches!(decision, PermissionDecision::Deny { .. }) {
            decision = PermissionDecision::Ask {
                reason: "OUTSIDE CONFINEMENT, with all your access".into(),
            };
        }
    }
    Ok(Checked {
        invocation,
        risk,
        unconfined,
        decision,
    })
}

impl Checked {
    pub fn risk(&self) -> ToolRisk {
        self.risk
    }

    /// Only a person may allow this, never a worker on their behalf.
    pub fn needs_a_person(&self) -> bool {
        self.risk == ToolRisk::Destructive || self.unconfined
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
