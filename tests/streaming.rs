mod support;

use std::sync::Arc;

use forge::agent::events::{Event, EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::openai_compatible::OpenAiCompatible;
use forge::providers::provider::{
    LlmProvider, ModelRequest, ModelResponse, ModelStopReason, ProviderError,
};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use serde_json::{Value, json};
use tokio::sync::mpsc;

fn sse(chunks: &[Value], done: bool) -> String {
    let mut body = String::from(": keep-alive\n\n");
    for chunk in chunks {
        body.push_str(&format!("data: {chunk}\r\n\r\n"));
    }
    if done {
        body.push_str("data: [DONE]\n\n");
    }
    body
}

fn delta(delta: Value) -> Value {
    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]})
}

fn finish(reason: &str) -> Value {
    json!({"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]})
}

fn usage() -> Value {
    json!({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 3}})
}

async fn stream(body: String) -> (Result<ModelResponse, ProviderError>, Vec<String>, Value) {
    let mock = support::serve(vec![(200, body)]).await;
    let provider = OpenAiCompatible::meta("k")
        .unwrap()
        .with_base_url(&mock.url);
    let (sender, mut receiver) = mpsc::channel(64);
    let request = ModelRequest {
        messages: vec![],
        tools: vec![],
        model: "m".into(),
        max_tokens: None,
        effort: None,
    };
    let response = provider
        .generate_streaming(request, sender, Default::default())
        .await;
    let mut deltas = Vec::new();
    while let Some(text) = receiver.recv().await {
        deltas.push(text);
    }
    let sent = mock.seen.lock().unwrap()[0].body.clone();
    (response, deltas, sent)
}

#[tokio::test]
async fn text_arrives_in_pieces_and_is_assembled() {
    let body = sse(
        &[
            delta(json!({"role": "assistant"})),
            delta(json!({"content": "héllo "})),
            delta(json!({"content": "wörld"})),
            finish("stop"),
            usage(),
        ],
        true,
    );
    let (response, deltas, sent) = stream(body).await;
    let response = response.unwrap();
    assert_eq!(deltas, ["héllo ", "wörld"]);
    assert_eq!(response.text, "héllo wörld");
    assert_eq!(response.stop_reason, ModelStopReason::Stop);
    assert_eq!(response.usage.unwrap().input_tokens, 7);
    assert_eq!(sent["stream"], true);
    assert_eq!(sent["stream_options"]["include_usage"], true);
}

#[tokio::test]
async fn tool_call_fragments_are_joined_by_index() {
    let call = |index: u32, id: Option<&str>, name: Option<&str>, args: &str| {
        delta(json!({"tool_calls": [{
            "index": index, "id": id,
            "function": {"name": name, "arguments": args}
        }]}))
    };
    let body = sse(
        &[
            call(0, Some("a"), Some("read_file"), "{\"pa"),
            call(1, Some("b"), Some("grep"), ""),
            call(0, None, None, "th\":\"x\"}"),
            call(1, None, None, "{\"pattern\":\"y\"}"),
            finish("tool_calls"),
        ],
        true,
    );
    let calls = stream(body).await.0.unwrap().tool_calls;
    assert_eq!(calls.len(), 2);
    assert_eq!(
        (calls[0].id.as_str(), calls[0].name.as_str()),
        ("a", "read_file")
    );
    assert_eq!(calls[0].args, json!({"path": "x"}));
    assert_eq!(calls[1].args, json!({"pattern": "y"}));
}

#[tokio::test]
async fn a_stream_that_stops_early_is_an_error_not_an_answer() {
    for body in [
        sse(&[delta(json!({"content": "half"}))], false),
        sse(&[delta(json!({"content": "half"}))], true),
    ] {
        let error = stream(body).await.0.unwrap_err();
        assert!(matches!(error, ProviderError::Transient(_)), "{error:?}");
    }
}

#[tokio::test]
async fn an_error_inside_the_stream_is_reported() {
    let body = sse(&[json!({"error": {"message": "overloaded"}})], false);
    let error = stream(body).await.0.unwrap_err();
    assert!(error.to_string().contains("overloaded"));
}

#[tokio::test]
async fn the_loop_emits_deltas_but_records_only_the_message() {
    let body = sse(
        &[
            delta(json!({"content": "a"})),
            delta(json!({"content": "b"})),
            finish("stop"),
        ],
        true,
    );
    let mock = support::serve(vec![(200, body)]).await;
    let provider = OpenAiCompatible::meta("k")
        .unwrap()
        .with_base_url(&mock.url);
    let runtime = Runtime::new(
        Arc::new(provider),
        Arc::new(ToolRegistry::default()),
        RunConfig::new("m", "/repo".into()),
    );
    let mut log = MemoryLog::default();
    let (sender, mut receiver) = mpsc::channel::<Event>(64);
    let reason = runtime
        .run("go", &mut log, sender, Default::default())
        .await
        .unwrap();
    assert_eq!(reason, StopReason::FinalResponse);

    let mut live = Vec::new();
    while let Some(event) = receiver.recv().await {
        match event.payload {
            EventPayload::AssistantDelta { text } => live.push(text),
            EventPayload::AssistantMessage { text, .. } => live.push(format!("={text}")),
            _ => {}
        }
    }
    assert_eq!(live, ["a", "b", "=ab"]);
    assert!(
        !log.events()
            .iter()
            .any(|e| matches!(e.payload, EventPayload::AssistantDelta { .. }))
    );
}
