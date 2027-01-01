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
//! Each request goes through the same streaming path the agent uses (a model
//! can behave differently when streamed), with room for a reasoning preamble,
//! and a wrong-shaped answer gets one more try before it counts.
//!
//! NAIVE: one pass proves the format works, not that the model uses tools
//! well. A cheap model can pass this and still loop badly, and a good one can
//! fail it on a bad draw. This is a floor, not a quality ranking: a failure
//! means this probe failed, and the picker lets a person use the model anyway.

use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::provider::{
    LlmProvider, ModelMessage, ModelRequest, ModelResponse, ModelStopReason, ModelToolCall,
    ProviderError,
};
use crate::tools::registry::ToolSchema;

/// One request, not the whole probe. A model that is merely slow should not
/// hang `forge login`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// Room for a reasoning preamble. Too small and a reasoning model spends it
/// all thinking and reports an empty reply (the first cap, 512, did exactly
/// that to a model that works fine in the agent).
const PROBE_MAX_TOKENS: u32 = 2048;

/// A model that answers in the wrong shape once gets one more go: a sampled
/// reply can miss the tool on a bad draw. Errors from the provider are not
/// retried; they are not the model's fault and will not change.
const ATTEMPTS: usize = 2;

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

/// One request with a time limit, streamed like the agent's own. The text
/// pieces are thrown away; only the whole reply is judged. A failure becomes a
/// readable reason.
async fn ask(
    provider: &dyn LlmProvider,
    request: ModelRequest,
    cancel: &CancellationToken,
) -> Result<ModelResponse, String> {
    let (deltas, mut pieces) = mpsc::channel::<String>(64);
    let work = tokio::time::timeout(
        PROBE_TIMEOUT,
        provider.generate_streaming(request, deltas, cancel.clone()),
    );
    // Drained while the request runs, or a full channel would stall it. It
    // ends when the provider drops its sender.
    let drain = async { while pieces.recv().await.is_some() {} };
    let (answer, ()) = tokio::join!(work, drain);
    match answer {
        Err(_) => Err(format!("no answer in {}s", PROBE_TIMEOUT.as_secs())),
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => Err(describe(&error)),
    }
}

/// Said when a reply was cut off by the cap, which is a different problem
/// from the model not knowing how to call a tool.
fn cut_off(response: &ModelResponse) -> Option<String> {
    (response.stop_reason == ModelStopReason::MaxTokens).then(|| {
        format!(
            "it ran out of its {PROBE_MAX_TOKENS}-token allowance before finishing (a model that thinks a lot may need more)"
        )
    })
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
        effort: None,
    };

    let opening = vec![
        ModelMessage::System {
            content: "You are being tested. Use the tool you are given.".into(),
        },
        ModelMessage::User {
            content: format!("Call {TOOL} with the word \"forge\"."),
        },
    ];
    let mut reason = String::new();
    let mut good = None;
    for attempt in 0..ATTEMPTS {
        match ask(provider, request(opening.clone()), cancel).await {
            // Keep the first complaint if the retry only found a worse one.
            Err(why) => {
                checks[0].status = Status::Fail(if attempt == 0 { why } else { reason });
                return verdict(checks);
            }
            Ok(response) => match well_formed(&response) {
                Ok(call) => {
                    good = Some((response.clone(), call.clone()));
                    break;
                }
                Err(why) => reason = cut_off(&response).unwrap_or(why),
            },
        }
    }
    let Some((first, call)) = good else {
        checks[0].status = Status::Fail(format!("{reason} (tried {ATTEMPTS} times)"));
        return verdict(checks);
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
        images: Vec::new(),
    });
    let mut outcome = Status::Skipped;
    for _ in 0..ATTEMPTS {
        outcome = match ask(provider, request(follow_up.clone()), cancel).await {
            // Not the model's fault and not going to change: stop.
            Err(reason) => {
                outcome = Status::Fail(reason);
                break;
            }
            Ok(r) if !r.tool_calls.is_empty() => {
                Status::Fail("it called the tool again instead of answering".into())
            }
            Ok(r) if r.text.trim().is_empty() => {
                Status::Fail(cut_off(&r).unwrap_or_else(|| "the reply was empty".into()))
            }
            Ok(_) => Status::Pass,
        };
        if outcome == Status::Pass {
            break;
        }
    }
    checks[1].status = outcome;
    verdict(checks)
}
