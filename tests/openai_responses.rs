mod support;

use forge::providers::catalog::find;
use forge::providers::provider::{
    Image, ImageKind, LlmProvider, ModelMessage, ModelRequest, ModelResponse, ModelStopReason, ProviderError,
};
use forge::tools::registry::ToolSchema;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn request(messages: Vec<ModelMessage>) -> ModelRequest {
    ModelRequest {
        messages,
        tools: vec![ToolSchema {
            name: "read_file".into(),
            description: "Read a file.".into(),
            parameters: json!({"type": "object"}),
        }],
        model: "gpt-x".into(),
        max_tokens: Some(100),
        effort: Some("high".into()),
    }
}

fn user() -> ModelMessage {
    ModelMessage::User { content: "hi".into() }
}

fn result(images: Vec<Image>, ok: bool) -> ModelMessage {
    ModelMessage::Tool { tool_call_id: "c1".into(), content: "text".into(), ok, images }
}

fn provider(url: &str) -> Arc<dyn LlmProvider> {
    forge::providers::connect(find("openai").unwrap(), url, Some("k-secret".into())).unwrap()
}

/// What a model that thinks, says something and calls a tool gives back.
fn items() -> Value {
    json!([
        {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "gAAA"},
        {"type": "message", "id": "m1", "role": "assistant", "phase": "commentary",
         "content": [{"type": "output_text", "text": "Reading."}]},
        {"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "read_file",
         "arguments": "{\"path\":\"a\"}"}
    ])
}

fn done(output: Value) -> Value {
    json!({"status": "completed", "error": null, "incomplete_details": null, "output": output,
           "usage": {"input_tokens": 75, "input_tokens_details": {"cached_tokens": 50},
                     "output_tokens": 9, "total_tokens": 84}})
}

fn stream(events: &[Value]) -> String {
    events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect()
}

async fn streamed(body: String) -> (Result<ModelResponse, ProviderError>, String) {
    let mock = support::serve(vec![(200, body)]).await;
    let (sender, mut heard) = tokio::sync::mpsc::channel(64);
    let reply = provider(&mock.url)
        .generate_streaming(request(vec![user()]), sender, CancellationToken::new())
        .await;
    let mut text = String::new();
    while let Some(delta) = heard.recv().await {
        text.push_str(&delta);
    }
    (reply, text)
}

#[tokio::test]
async fn the_thinking_of_a_reply_goes_back_with_the_result_of_its_call() {
    let last = json!([{"type": "message", "content": [{"type": "output_text", "text": "Done."}]}]);
    let mock = support::serve(vec![(200, done(items()).to_string()), (200, done(last).to_string())]).await;
    let provider = provider(&mock.url);
    let first = provider.generate(request(vec![user()]), CancellationToken::new()).await.unwrap();
    assert_eq!((first.text.as_str(), first.stop_reason), ("Reading.", ModelStopReason::ToolCalls));
    assert_eq!(first.tool_calls[0].args, json!({"path": "a"}));
    let usage = first.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens, usage.cached_input_tokens), (75, 9, Some(50)));

    let said = ModelMessage::Assistant { content: first.text, tool_calls: first.tool_calls };
    let second = provider
        .generate(request(vec![user(), said, result(Vec::new(), true)]), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((second.text.as_str(), second.stop_reason), ("Done.", ModelStopReason::Stop));

    let seen = mock.seen.lock().unwrap();
    assert!(seen[0].head.starts_with("post /v1/responses ") && seen[0].head.contains("bearer k-secret"));
    let body = &seen[0].body;
    assert_eq!((&body["store"], &body["reasoning"]["effort"]), (&json!(false), &json!("high")));
    assert_eq!((&body["tools"][0]["name"], &body["tools"][0]["strict"]), (&json!("read_file"), &json!(false)));
    let input = seen[1].body["input"].as_array().unwrap();
    assert_eq!(Value::from(input[1..4].to_vec()), items(), "as it came, thinking and phase included");
    assert_eq!(input[4], json!({"type": "function_call_output", "call_id": "c1", "output": "text"}));
}

#[tokio::test]
async fn a_history_from_an_earlier_run_is_sent_without_its_thinking() {
    let mock = support::serve(vec![(200, done(json!([])).to_string())]).await;
    let call = forge::providers::provider::ModelToolCall {
        id: "c1".into(),
        name: "read_file".into(),
        args: json!({"path": "a"}),
    };
    let image = Image { kind: ImageKind::Png, data: vec![1, 2, 3].into() };
    let history = vec![
        ModelMessage::System { content: "rules".into() },
        user(),
        ModelMessage::Assistant { content: "Reading.".into(), tool_calls: vec![call] },
        result(vec![image], false),
        ModelMessage::Assistant { content: "Done.".into(), tool_calls: Vec::new() },
    ];
    provider(&mock.url).generate(request(history), CancellationToken::new()).await.unwrap();
    assert_eq!(
        mock.seen.lock().unwrap()[0].body["input"],
        json!([
            {"role": "developer", "content": "rules"},
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "Reading.", "phase": "commentary"},
            {"type": "function_call", "call_id": "c1", "name": "read_file", "arguments": "{\"path\":\"a\"}"},
            {"type": "function_call_output", "call_id": "c1", "output": [
                {"type": "input_text", "text": "Error: text"},
                {"type": "input_image", "image_url": "data:image/png;base64,AQID"}]},
            {"role": "assistant", "content": "Done.", "phase": "final_answer"}
        ])
    );
}

#[tokio::test]
async fn a_stream_gives_the_text_as_it_comes_and_the_same_reply_at_the_end() {
    let delta = |index, text| json!({"type": "response.output_text.delta", "output_index": index, "delta": text});
    let item = |index: usize| json!({"type": "response.output_item.done", "output_index": index, "item": items()[index]});
    let mut more = items()[1].clone();
    more["content"][0]["text"] = json!("Now.");
    let (reply, heard) = streamed(stream(&[
        json!({"type": "response.created", "response": {"status": "in_progress"}}),
        item(0),
        delta(1, "Read"),
        delta(1, "ing."),
        item(1),
        json!({"type": "response.function_call_arguments.delta", "output_index": 2, "delta": "{"}),
        item(2),
        delta(3, "Now."),
        json!({"type": "response.output_item.done", "output_index": 3, "item": more}),
        json!({"type": "response.completed", "response": done(json!([]))}),
    ]))
    .await;
    let reply = reply.unwrap();
    assert_eq!(heard, "Reading.\n\nNow.");
    assert_eq!(reply.text, heard);
    assert_eq!(reply.tool_calls.len(), 1);
    assert_eq!(reply.stop_reason, ModelStopReason::ToolCalls);
}

#[tokio::test]
async fn a_reply_that_did_not_end_well_is_not_taken_for_one_that_did() {
    let transient = |r: &Result<_, _>| matches!(r, Err(ProviderError::Transient(_)));
    let delta = json!({"type": "response.output_text.delta", "output_index": 0, "delta": "Hal"});
    let (cut, _) = streamed(stream(std::slice::from_ref(&delta))).await;
    assert!(transient(&cut), "{cut:?}");

    let failed = |code: &str| {
        let error = json!({"code": code, "message": "why"});
        stream(&[json!({"type": "response.failed", "response": {"status": "failed", "error": error}})])
    };
    assert!(transient(&streamed(failed("server_error")).await.0));
    let wrong = streamed(failed("invalid_prompt")).await.0;
    assert!(matches!(&wrong, Err(ProviderError::Other(m)) if m.contains("why")), "{wrong:?}");
    let error = streamed(stream(&[json!({"type": "error", "code": "overloaded", "message": "busy"})])).await.0;
    assert!(matches!(&error, Err(ProviderError::Transient(m)) if m.contains("busy")), "{error:?}");

    let full = json!({"type": "response.incomplete", "response": {"status": "incomplete",
        "incomplete_details": {"reason": "max_output_tokens"}, "output": items()}});
    assert_eq!(streamed(stream(&[full])).await.0.unwrap().stop_reason, ModelStopReason::MaxTokens);
}
