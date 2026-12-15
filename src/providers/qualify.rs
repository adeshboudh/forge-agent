//! Does this model fit the agent? Ask it, instead of trusting a model list.
//!
//! A provider's `/models` endpoint mostly lists ids and says nothing reliable
//! about tool calling. The loop depends on exactly two behaviours, so we probe
//! those with two tiny requests:
//!
//! 1. given a tool, the model answers with a well-formed call to it;
//! 2. given that call's result, the model answers in plain text. Many
//!    "OpenAI-compatible" servers pass step 1 and break here, because the
//!    follow-up turn needs the call id echoed back in a particular shape.
//!
//! This works through `LlmProvider` only, so it is provider-agnostic
//! (ARCHITECTURE.md 3.1) and tests drive it with the fake provider.
//!
//! NAIVE: one pass proves the format works once, not that the model uses tools
//! well. A cheap model can pass this and still loop badly. This is a floor,
//! not a quality ranking.

use std::time::Duration;

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::provider::{
    LlmProvider, ModelMessage, ModelRequest, ModelResponse, ModelToolCall, ProviderError,
};
use crate::tools::registry::ToolSchema;

/// One request, not the whole probe. A model that is merely slow should not
/// hang `forge login`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// Room for a short reasoning preamble. Too small and a reasoning model spends
/// it all thinking and reports an empty reply.
const PROBE_MAX_TOKENS: u32 = 512;

const TOOL: &str = "probe_echo";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail(String),
    /// A required check that could not run because an earlier one failed.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    /// An advisory check never blocks a model; it explains a degraded mode.
    pub required: bool,
    pub status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub model: String,
    pub checks: Vec<Check>,
}

impl Verdict {
    /// Every required check passed.
    pub fn fits(&self) -> bool {
        self.checks
            .iter()
            .all(|c| !c.required || c.status == Status::Pass)
    }

    /// Why not, in one line for the picker. `None` when it fits.
    pub fn why_not(&self) -> Option<String> {
        self.checks
            .iter()
            .find_map(|c| match (&c.status, c.required) {
                (Status::Fail(reason), true) => Some(format!("{}: {reason}", c.name)),
                _ => None,
            })
    }

    /// Advisory checks that failed: the model works but something is degraded.
    pub fn warnings(&self) -> Vec<String> {
        self.checks
            .iter()
            .filter_map(|c| match (&c.status, c.required) {
                (Status::Fail(reason), false) => Some(format!("{}: {reason}", c.name)),
                _ => None,
            })
            .collect()
    }
}

fn echo_tool() -> ToolSchema {
    ToolSchema {
        name: TOOL.into(),
        description: "Echo a word back. Used only to test tool calling.".into(),
        parameters: json!({
            "type": "object",
            "properties": {"word": {"type": "string"}},
            "required": ["word"],
        }),
    }
}

/// One request with a time limit. A failure becomes a readable reason.
async fn ask(
    provider: &dyn LlmProvider,
    request: ModelRequest,
    cancel: &CancellationToken,
) -> Result<ModelResponse, String> {
    match tokio::time::timeout(PROBE_TIMEOUT, provider.generate(request, cancel.clone())).await {
        Err(_) => Err(format!("no answer in {}s", PROBE_TIMEOUT.as_secs())),
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => Err(describe(&error)),
    }
}

/// What the user should do about it, not just what the server said.
fn describe(error: &ProviderError) -> String {
    match error {
        ProviderError::Auth(m) => format!("the key was rejected ({m})"),
        ProviderError::Transient(m) => {
            format!("the provider is unavailable or rate limiting ({m})")
        }
        ProviderError::Cancelled => "cancelled".into(),
        other => format!("{other:?}"),
    }
}

/// Is this a well-formed call to the probe tool? The adapter hands malformed
/// argument text through as a JSON string, so "is an object" is the check that
/// the arguments were real JSON.
fn well_formed(response: &ModelResponse) -> Result<&ModelToolCall, String> {
    let Some(call) = response.tool_calls.first() else {
        let said: String = response.text.chars().take(60).collect();
        return Err(format!(
            "it answered in text instead of calling the tool ({said:?})"
        ));
    };
    if call.name != TOOL {
        return Err(format!("it called {:?}, which was not offered", call.name));
    }
    if call.id.is_empty() {
        return Err("the call has no id to answer".into());
    }
    match call.args.get("word") {
        Some(word) if word.is_string() => Ok(call),
        _ => Err(format!(
            "the arguments were not {{\"word\": ...}}: {}",
            call.args
        )),
    }
}

/// Run both probes against `model`.
///
/// Required checks stop at the first failure (a model that cannot call a tool
/// cannot be asked what it does with the result), and the rest are `Skipped`
/// so the picker can still say what was not tried.
pub async fn qualify(
    provider: &dyn LlmProvider,
    model: &str,
    cancel: &CancellationToken,
) -> Verdict {
    let mut checks = vec![
        Check {
            name: "calls a tool",
            required: true,
            status: Status::Skipped,
        },
        Check {
            name: "answers after a tool result",
            required: true,
            status: Status::Skipped,
        },
        Check {
            name: "reports token usage",
            required: false,
            status: Status::Skipped,
        },
    ];
    let verdict = |checks| Verdict {
        model: model.into(),
        checks,
    };
    let request = |messages| ModelRequest {
        messages,
        tools: vec![echo_tool()],
        model: model.into(),
        max_tokens: Some(PROBE_MAX_TOKENS),
    };

    let opening = vec![
        ModelMessage::System {
            content: "You are being tested. Use the tool you are given.".into(),
        },
        ModelMessage::User {
            content: format!("Call {TOOL} with the word \"forge\"."),
        },
    ];
    let first = match ask(provider, request(opening.clone()), cancel).await {
        Ok(response) => response,
        Err(reason) => {
            checks[0].status = Status::Fail(reason);
            return verdict(checks);
        }
    };
    let call = match well_formed(&first) {
        Ok(call) => call.clone(),
        Err(reason) => {
            checks[0].status = Status::Fail(reason);
            return verdict(checks);
        }
    };
    checks[0].status = Status::Pass;

    // Usage is how context fullness is measured (compaction, the gauge), so
    // a model that omits it still works but compacts blind.
    checks[2].status = match first.usage {
        Some(u) if u.input_tokens > 0 => Status::Pass,
        _ => Status::Fail("no token counts, so context fullness cannot be measured".into()),
    };

    let mut follow_up = opening;
    follow_up.push(ModelMessage::Assistant {
        content: first.text.clone(),
        tool_calls: vec![call.clone()],
    });
    follow_up.push(ModelMessage::Tool {
        tool_call_id: call.id.clone(),
        content: "forge".into(),
        ok: true,
    });
    checks[1].status = match ask(provider, request(follow_up), cancel).await {
        Err(reason) => Status::Fail(reason),
        Ok(r) if !r.tool_calls.is_empty() => {
            Status::Fail("it called the tool again instead of answering".into())
        }
        Ok(r) if r.text.trim().is_empty() => Status::Fail("the reply was empty".into()),
        Ok(_) => Status::Pass,
    };
    verdict(checks)
}
