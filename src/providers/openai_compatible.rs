//! Adapter for OpenAI-compatible Chat Completions, configured for Meta's Model
//! API. Every wire-format detail stays in this file (ARCHITECTURE.md section 7).
//!
//! NAIVE: no streaming, so a very long reply can hit the server's time limit,
//! and no retries. Chat Completions also drops the model's reasoning between
//! turns; Meta's Responses API carries it and is the likely next adapter.

use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::provider::{
    GenerateFuture, LlmProvider, ModelMessage, ModelRequest, ModelResponse, ModelStopReason,
    ModelToolCall, ModelUsage, ProviderCapabilities, ProviderError,
};

pub const META_BASE_URL: &str = "https://api.meta.ai/v1";
pub const META_DEFAULT_MODEL: &str = "muse-spark-1.3-contributor";

/// Not `Debug`: it holds the API key.
pub struct OpenAiCompatible {
    client: Client,
    base_url: String,
    api_key: String,
}

impl OpenAiCompatible {
    pub fn meta(api_key: impl Into<String>) -> Result<Self, ProviderError> {
        let client = Client::builder()
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| ProviderError::Other(format!("cannot build HTTP client: {e}")))?;
        Ok(Self {
            client,
            base_url: META_BASE_URL.into(),
            api_key: api_key.into(),
        })
    }

    /// The key is sent to whatever host this names.
    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.trim_end_matches('/').into();
        self
    }

    async fn send(&self, request: ModelRequest) -> Result<ModelResponse, ProviderError> {
        let response = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .bearer_auth(&self.api_key)
            .json(&encode(&request))
            .send()
            .await
            .map_err(transport)?;

        let status = response.status();
        let body = response.bytes().await.map_err(transport)?;
        if !status.is_success() {
            return Err(failure(status, &body));
        }
        decode(&body)
    }
}

impl LlmProvider for OpenAiCompatible {
    fn id(&self) -> &str {
        "meta"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            tool_calling: true,
            max_context_tokens: Some(1_048_576),
            ..Default::default()
        }
    }

    fn generate(&self, request: ModelRequest, cancel: CancellationToken) -> GenerateFuture<'_> {
        Box::pin(async move {
            tokio::select! {
                biased;
                // Dropping the request future closes the connection.
                () = cancel.cancelled() => Err(ProviderError::Cancelled),
                response = self.send(request) => response,
            }
        })
    }
}

fn encode(request: &ModelRequest) -> Value {
    let messages: Vec<Value> = request.messages.iter().map(encode_message).collect();
    let mut body = json!({ "model": request.model, "messages": messages });
    if let Some(max) = request.max_tokens {
        body["max_completion_tokens"] = max.into();
    }
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }})
            })
            .collect();
    }
    body
}

fn encode_message(message: &ModelMessage) -> Value {
    match message {
        ModelMessage::System { content } => json!({"role": "system", "content": content}),
        ModelMessage::User { content } => json!({"role": "user", "content": content}),
        ModelMessage::Assistant {
            content,
            tool_calls,
        } => {
            if tool_calls.is_empty() {
                return json!({"role": "assistant", "content": content});
            }
            let calls: Vec<Value> = tool_calls
                .iter()
                .map(|call| {
                    // Arguments travel as a string of JSON, not as an object.
                    let arguments = match &call.args {
                        Value::String(raw) => raw.clone(),
                        parsed => parsed.to_string(),
                    };
                    json!({"id": call.id, "type": "function",
                           "function": {"name": call.name, "arguments": arguments}})
                })
                .collect();
            let content = (!content.is_empty()).then_some(content);
            json!({"role": "assistant", "content": content, "tool_calls": calls})
        }
        ModelMessage::Tool {
            tool_call_id,
            content,
            ok,
        } => {
            // There is no error flag on the wire, so say it in the text.
            let content = if *ok {
                content.clone()
            } else {
                format!("Error: {content}")
            };
            json!({"role": "tool", "tool_call_id": tool_call_id, "content": content})
        }
    }
}

#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    content: Option<String>,
    tool_calls: Option<Vec<Call>>,
}

#[derive(Deserialize)]
struct Call {
    id: String,
    function: Function,
}

#[derive(Deserialize)]
struct Function {
    name: String,
    arguments: String,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: u64,
    completion_tokens: u64,
    prompt_tokens_details: Option<PromptDetails>,
}

#[derive(Deserialize)]
struct PromptDetails {
    cached_tokens: Option<u64>,
}

fn decode(body: &[u8]) -> Result<ModelResponse, ProviderError> {
    let completion: Completion = serde_json::from_slice(body)
        .map_err(|e| ProviderError::Other(format!("unreadable response: {e}")))?;
    let Some(choice) = completion.choices.into_iter().next() else {
        return Err(ProviderError::Other("response has no choices".into()));
    };

    let tool_calls = choice
        .message
        .tool_calls
        .unwrap_or_default()
        .into_iter()
        .map(|call| ModelToolCall {
            id: call.id,
            name: call.function.name,
            // Bad JSON is the model's mistake, so keep it and let validation say so.
            args: serde_json::from_str(&call.function.arguments)
                .unwrap_or(Value::String(call.function.arguments)),
        })
        .collect();

    let stop_reason = match choice.finish_reason.as_deref() {
        Some("stop") => ModelStopReason::Stop,
        Some("tool_calls") => ModelStopReason::ToolCalls,
        Some("length") => ModelStopReason::MaxTokens,
        Some("content_filter") => ModelStopReason::ContentFilter,
        _ => ModelStopReason::Error,
    };

    Ok(ModelResponse {
        text: choice.message.content.unwrap_or_default(),
        tool_calls,
        stop_reason,
        usage: completion.usage.map(|u| ModelUsage {
            input_tokens: u.prompt_tokens,
            output_tokens: u.completion_tokens,
            cached_input_tokens: u.prompt_tokens_details.and_then(|d| d.cached_tokens),
        }),
    })
}

fn transport(error: reqwest::Error) -> ProviderError {
    ProviderError::Transient(format!("request failed: {error}"))
}

fn failure(status: StatusCode, body: &[u8]) -> ProviderError {
    // `{"error": {"message": ...}}`, though some errors have an empty body.
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_owned));
    let detail = match message {
        Some(message) => format!("HTTP {}: {message}", status.as_u16()),
        None => format!("HTTP {}", status.as_u16()),
    };
    match status.as_u16() {
        401 | 403 => ProviderError::Auth(detail),
        429 | 500 | 502 | 503 => ProviderError::Transient(detail),
        // 504 is deliberately not transient: the same request times out again.
        _ => ProviderError::Other(detail),
    }
}
