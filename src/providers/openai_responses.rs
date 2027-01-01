//! Adapter for OpenAI's Responses API. Every detail of the format stays here
//! (ARCHITECTURE.md section 7); what goes over HTTP the same way as in Chat
//! Completions is borrowed from `openai_compatible`.
//!
//! Why a second one: from GPT-5.4 on, Chat Completions refuses tools together
//! with thinking, and an agent needs both. See docs/notes/responses-api.md.
//!
//! **Thinking between turns.** A reply is a list of items: thinking, text, calls.
//! OpenAI wants all of them back with the results of the calls, and the thinking
//! is encrypted, so nobody else can use it. The neutral `ModelMessage` has no
//! place for it. Instead of giving every provider a field that one understands,
//! this adapter remembers the items of each reply by the id of its first call,
//! and sends them again when that call comes back in the history.
//!
//! NAIVE: remembered in memory only. A worker serves one run, so the thinking
//! of earlier runs is gone, and the text and the calls are sent without it,
//! which the API takes. Codex writes the encrypted items to its log.
//!
//! `store: false` always: OpenAI keeps replies by default, and the session log
//! is ours.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::openai_compatible::{Events, OpenAiCompatible, WHOLE_REPLY_TIMEOUT, failure, heard, is_stream, transport};
use super::provider::{
    GenerateFuture, LlmProvider, ModelMessage, ModelRequest, ModelResponse, ModelStopReason, ModelToolCall,
    ModelUsage, ProviderCapabilities, ProviderError,
};

/// Not `Debug`: it holds the API key.
pub struct OpenAiResponses {
    http: OpenAiCompatible,
    /// The id of a reply's first call -> every item of that reply, as it came.
    replies: Mutex<HashMap<String, Vec<Value>>>,
}

impl OpenAiResponses {
    pub fn new(id: &str, base_url: &str, api_key: Option<String>) -> Result<Self, ProviderError> {
        Ok(Self {
            http: OpenAiCompatible::new(id, base_url, api_key)?,
            replies: Mutex::default(),
        })
    }

    async fn send(
        &self,
        request: ModelRequest,
        deltas: Option<mpsc::Sender<String>>,
    ) -> Result<ModelResponse, ProviderError> {
        let mut wire = self.encode(&request);
        let post = self.http.authorized(self.http.client.post(format!("{}/responses", self.http.base_url)));
        let idle = self.http.idle_timeout;
        let response = if deltas.is_some() {
            wire["stream"] = true.into();
            heard(idle, post.json(&wire).send()).await?
        } else {
            post.json(&wire).timeout(WHOLE_REPLY_TIMEOUT).send().await.map_err(transport)?
        };
        let status = response.status();
        let reply = if let Some(deltas) = deltas
            && status.is_success()
            && is_stream(&response)
        {
            read_stream(Events::new(response, idle), deltas).await?
        } else {
            let body = heard(idle, response.bytes()).await?;
            if !status.is_success() {
                return Err(failure(status, &body));
            }
            serde_json::from_slice(&body)
                .map_err(|e| ProviderError::Other(format!("unreadable response: {e}")))?
        };
        self.decode(reply)
    }

    fn encode(&self, request: &ModelRequest) -> Value {
        let replies = self.replies.lock().unwrap_or_else(PoisonError::into_inner);
        let mut input = Vec::with_capacity(request.messages.len());
        for message in &request.messages {
            encode_message(message, &replies, &mut input);
        }
        let mut body = json!({"model": request.model, "input": input, "store": false});
        if let Some(max) = request.max_tokens {
            body["max_output_tokens"] = max.into();
        }
        if let Some(effort) = &request.effort {
            body["reasoning"] = json!({"effort": effort});
        }
        if !request.tools.is_empty() {
            let tools = request.tools.iter().map(|t| {
                // Left out, `strict` is tried, and it changes which arguments are
                // required. The schemas of MCP servers were not written for that.
                json!({"type": "function", "name": t.name, "description": t.description,
                       "parameters": t.parameters, "strict": false})
            });
            body["tools"] = tools.collect();
        }
        body
    }

    fn decode(&self, reply: Reply) -> Result<ModelResponse, ProviderError> {
        if let Some(error) = reply.error {
            return Err(refused(&error));
        }
        let mut texts = Vec::new();
        let mut tool_calls = Vec::new();
        for item in &reply.output {
            match item["type"].as_str() {
                Some("message") => {
                    let parts = item["content"].as_array().into_iter().flatten();
                    let text: String =
                        parts.filter_map(|p| p["text"].as_str().or(p["refusal"].as_str())).collect();
                    if !text.is_empty() {
                        texts.push(text);
                    }
                }
                Some("function_call") => {
                    let word = |key: &str| item[key].as_str().unwrap_or_default().to_owned();
                    let arguments = word("arguments");
                    tool_calls.push(ModelToolCall {
                        id: word("call_id"),
                        name: word("name"),
                        // Bad JSON is the model's mistake: validation says so.
                        args: serde_json::from_str(&arguments).unwrap_or(Value::String(arguments)),
                    });
                }
                // Thinking, and whatever comes to exist later.
                _ => {}
            }
        }
        let why = reply.incomplete_details.as_ref().and_then(|d| d["reason"].as_str());
        let stop_reason = match (reply.status.as_deref(), why) {
            (Some("completed"), _) if tool_calls.is_empty() => ModelStopReason::Stop,
            (Some("completed"), _) => ModelStopReason::ToolCalls,
            (Some("incomplete"), Some("max_output_tokens")) => ModelStopReason::MaxTokens,
            (Some("incomplete"), Some("content_filter")) => ModelStopReason::ContentFilter,
            _ => ModelStopReason::Error,
        };
        if stop_reason == ModelStopReason::ToolCalls {
            let mut replies = self.replies.lock().unwrap_or_else(PoisonError::into_inner);
            replies.insert(tool_calls[0].id.clone(), reply.output);
        }
        Ok(ModelResponse {
            text: texts.join(BETWEEN),
            tool_calls,
            stop_reason,
            usage: reply.usage.map(|u| ModelUsage {
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
                cached_input_tokens: u.input_tokens_details.and_then(|d| d.cached_tokens),
            }),
        })
    }
}

impl LlmProvider for OpenAiResponses {
    fn id(&self) -> &str {
        self.http.id()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            tool_calling: true,
            streaming: true,
            reasoning: true,
            ..Default::default()
        }
    }

    fn generate(&self, request: ModelRequest, cancel: CancellationToken) -> GenerateFuture<'_> {
        Box::pin(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(ProviderError::Cancelled),
                response = self.send(request, None) => response,
            }
        })
    }

    fn generate_streaming(
        &self,
        request: ModelRequest,
        deltas: mpsc::Sender<String>,
        cancel: CancellationToken,
    ) -> GenerateFuture<'_> {
        Box::pin(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(ProviderError::Cancelled),
                response = self.send(request, Some(deltas)) => response,
            }
        })
    }
}

/// Between two messages of one reply, in the text and as it streams.
const BETWEEN: &str = "\n\n";

fn encode_message(message: &ModelMessage, replies: &HashMap<String, Vec<Value>>, input: &mut Vec<Value>) {
    match message {
        ModelMessage::System { content } => input.push(json!({"role": "developer", "content": content})),
        ModelMessage::User { content } => input.push(json!({"role": "user", "content": content})),
        ModelMessage::Assistant { content, tool_calls } => {
            if let Some(items) = tool_calls.first().and_then(|first| replies.get(&first.id)) {
                input.extend(items.iter().cloned());
                return;
            }
            if !content.is_empty() {
                // Without it, OpenAI warns, words said before a call may be taken
                // for the final answer, and the model stops early.
                let phase = if tool_calls.is_empty() { "final_answer" } else { "commentary" };
                input.push(json!({"role": "assistant", "content": content, "phase": phase}));
            }
            for call in tool_calls {
                let arguments = match &call.args {
                    Value::String(raw) => raw.clone(),
                    parsed => parsed.to_string(),
                };
                input.push(json!({"type": "function_call", "call_id": call.id,
                                  "name": call.name, "arguments": arguments}));
            }
        }
        ModelMessage::Tool { tool_call_id, content, ok, images } => {
            // There is no error flag here either, so the text says it.
            let text = if *ok { content.clone() } else { format!("Error: {content}") };
            let output = if images.is_empty() {
                Value::String(text)
            } else {
                // A picture may stay in the result it belongs to. In Chat
                // Completions it has to pose as something the user sent.
                let mut parts = vec![json!({"type": "input_text", "text": text})];
                parts.extend(images.iter().map(|image| {
                    let data = BASE64_STANDARD.encode(&image.data);
                    json!({"type": "input_image",
                           "image_url": format!("data:{};base64,{data}", image.kind.mime())})
                }));
                Value::Array(parts)
            };
            input.push(json!({"type": "function_call_output", "call_id": tool_call_id, "output": output}));
        }
    }
}

#[derive(Deserialize)]
struct Reply {
    status: Option<String>,
    #[serde(default)]
    output: Vec<Value>,
    usage: Option<Usage>,
    error: Option<Value>,
    incomplete_details: Option<Value>,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
    input_tokens_details: Option<InputDetails>,
}

#[derive(Deserialize)]
struct InputDetails {
    cached_tokens: Option<u64>,
}

/// An error that came inside a reply that began well.
fn refused(error: &Value) -> ProviderError {
    let message = error["message"].as_str().unwrap_or("unknown error");
    match error["code"].as_str() {
        // The request is wrong, and asking again will not change it.
        Some(code) if code.starts_with("invalid") || code.contains("policy") => {
            ProviderError::Other(format!("{code}: {message}"))
        }
        _ => ProviderError::Transient(format!("stream error: {message}")),
    }
}

/// Events with a `type`. Only three kinds matter: text as it comes, an item that
/// is whole, and the end. The fragments of a call's arguments are skipped, since
/// the whole item repeats them.
async fn read_stream(mut events: Events, deltas: mpsc::Sender<String>) -> Result<Reply, ProviderError> {
    let mut items: BTreeMap<u64, Value> = BTreeMap::new();
    let mut speaking = None;
    while let Some(data) = events.next().await? {
        if data == b"[DONE]" {
            break;
        }
        let mut event: Value = serde_json::from_slice(&data)
            .map_err(|e| ProviderError::Other(format!("unreadable stream: {e}")))?;
        let index = event["output_index"].as_u64().unwrap_or_default();
        match event["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" | "response.refusal.delta" => {
                let Some(text) = event["delta"].as_str().filter(|t| !t.is_empty()) else {
                    continue;
                };
                let gap = if speaking.is_some_and(|before| before != index) { BETWEEN } else { "" };
                speaking = Some(index);
                // Nobody listening is not a reason to fail the reply.
                let _ = deltas.send(format!("{gap}{text}")).await;
            }
            "response.output_item.done" => {
                items.insert(index, event["item"].take());
            }
            "response.completed" | "response.incomplete" | "response.failed" => {
                let mut reply: Reply = serde_json::from_value(event["response"].take())
                    .map_err(|e| ProviderError::Other(format!("unreadable stream: {e}")))?;
                if reply.output.is_empty() {
                    reply.output = items.into_values().collect();
                }
                return Ok(reply);
            }
            // Its fields are at the top, or under `error`.
            "error" => {
                return Err(refused(if event["error"].is_object() { &event["error"] } else { &event }));
            }
            _ => {}
        }
    }
    // A dropped connection looks like a short reply. Never act on one.
    Err(ProviderError::Transient("the stream ended before the reply did".into()))
}
