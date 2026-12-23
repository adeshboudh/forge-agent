//! A provider that replays a script instead of calling a model.
//!
//! Written before any real adapter, so the loop is proven deterministically
//! and for free. It is also the only reliable way to reach rare paths: invented
//! tool names, bad arguments, turn caps, cancellation.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::provider::{
    GenerateFuture, LlmProvider, ModelRequest, ModelResponse, ModelStopReason, ModelToolCall,
    ModelUsage, ProviderCapabilities, ProviderError,
};

/// One scripted reply. A tool call with an empty id gets one assigned.
#[derive(Debug, Clone, Default)]
pub struct FakeTurn {
    pub text: String,
    pub tool_calls: Vec<ModelToolCall>,
    /// Inferred from the tool calls when `None`.
    pub stop_reason: Option<ModelStopReason>,
    pub usage: Option<ModelUsage>,
}

/// A final answer.
pub fn says(text: &str) -> FakeTurn {
    FakeTurn {
        text: text.into(),
        ..Default::default()
    }
}

pub fn calls_tool(name: &str, args: Value) -> FakeTurn {
    calls_tools([(name, args)])
}

/// Several calls in one turn.
pub fn calls_tools<'a>(calls: impl IntoIterator<Item = (&'a str, Value)>) -> FakeTurn {
    let tool_calls = calls
        .into_iter()
        .map(|(name, args)| ModelToolCall {
            id: String::new(),
            name: name.into(),
            args,
        })
        .collect();
    FakeTurn {
        tool_calls,
        ..Default::default()
    }
}

struct State {
    script: VecDeque<FakeTurn>,
    requests: Vec<ModelRequest>,
    calls_issued: u32,
}

pub struct FakeProvider {
    /// `generate` takes `&self`, so changing state needs a lock.
    state: Mutex<State>,
    capabilities: ProviderCapabilities,
    /// The error, and how many more requests get it.
    failure: Mutex<Option<(usize, ProviderError)>>,
}

impl FakeProvider {
    pub fn new(script: Vec<FakeTurn>) -> Self {
        Self {
            state: Mutex::new(State {
                script: script.into(),
                requests: Vec::new(),
                calls_issued: 0,
            }),
            capabilities: ProviderCapabilities {
                tool_calling: true,
                max_context_tokens: Some(128_000),
                ..Default::default()
            },
            failure: Mutex::new(None),
        }
    }

    pub fn failing_with(self, error: ProviderError) -> Self {
        self.failing_times(usize::MAX, error)
    }

    /// Fail this many requests, then follow the script.
    pub fn failing_times(mut self, times: usize, error: ProviderError) -> Self {
        self.failure = Mutex::new(Some((times, error)));
        self
    }

    pub fn with_capabilities(mut self, capabilities: ProviderCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Every request received, for asserting on what the harness sent.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.lock().requests.clone()
    }

    pub fn remaining(&self) -> usize {
        self.lock().script.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("fake provider lock poisoned")
    }

    fn reply(
        &self,
        request: ModelRequest,
        cancel: &CancellationToken,
    ) -> Result<ModelResponse, ProviderError> {
        let mut state = self.lock();
        state.requests.push(request);

        if let Some((left, error)) = self.failure.lock().expect("lock").as_mut()
            && *left > 0
        {
            *left -= 1;
            return Err(error.clone());
        }
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let Some(turn) = state.script.pop_front() else {
            // A silent default would hide a loop that failed to stop.
            return Err(ProviderError::Other(format!(
                "fake provider script exhausted at request {}",
                state.requests.len()
            )));
        };

        let mut tool_calls = turn.tool_calls;
        for call in &mut tool_calls {
            if call.id.is_empty() {
                state.calls_issued += 1;
                call.id = format!("call_{}", state.calls_issued);
            }
        }
        let inferred = if tool_calls.is_empty() {
            ModelStopReason::Stop
        } else {
            ModelStopReason::ToolCalls
        };

        Ok(ModelResponse {
            text: turn.text,
            tool_calls,
            stop_reason: turn.stop_reason.unwrap_or(inferred),
            usage: Some(turn.usage.unwrap_or_default()),
        })
    }
}

impl LlmProvider for FakeProvider {
    fn id(&self) -> &str {
        "fake"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities
    }

    fn generate(&self, request: ModelRequest, cancel: CancellationToken) -> GenerateFuture<'_> {
        // The lock is taken and released inside `reply`, never across an await.
        Box::pin(async move { self.reply(request, &cancel) })
    }
}
