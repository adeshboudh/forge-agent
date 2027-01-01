mod support;

use forge::providers::openai_compatible::OpenAiCompatible;
use forge::providers::provider::{
    Image, ImageKind, LlmProvider, ModelMessage, ModelRequest, ModelResponse, ModelStopReason, ModelToolCall,
    ProviderError,
};
use forge::tools::registry::ToolSchema;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const KEY: &str = "LLM_1_secret";

fn request(messages: Vec<ModelMessage>) -> ModelRequest {
    ModelRequest {
        messages,
        tools: vec![ToolSchema {
            name: "read_file".into(),
            description: "Read a file.".into(),
            parameters: json!({"type": "object"}),
        }],
        model: "muse-spark-1.3".into(),
        max_tokens: Some(100),
        effort: None,
    }
}

fn user() -> Vec<ModelMessage> {
    vec![ModelMessage::User {
        content: "hi".into(),
    }]
}

fn reply(message: Value, finish: &str) -> String {
    json!({
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": 25, "completion_tokens": 19, "total_tokens": 44}
    })
    .to_string()
}

async fn call(status: u16, body: String) -> Result<ModelResponse, ProviderError> {
    let mock = support::serve(vec![(status, body)]).await;
    provider(&mock.url)
        .generate(request(user()), CancellationToken::new())
        .await
}

fn provider(url: &str) -> OpenAiCompatible {
    OpenAiCompatible::meta(KEY).unwrap().with_base_url(url)
}

#[tokio::test]
async fn sends_the_chat_completions_shape() {
    let mock = support::serve(vec![(
        200,
        reply(json!({"role": "assistant", "content": "ok"}), "stop"),
    )])
    .await;
    let history = vec![
        ModelMessage::System {
            content: "rules".into(),
        },
        ModelMessage::User {
            content: "go".into(),
        },
        ModelMessage::Assistant {
            content: String::new(),
            tool_calls: vec![
                ModelToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    args: json!({"path": "a"}),
                },
                // What the adapter stores when arguments were not JSON.
                ModelToolCall {
                    id: "c2".into(),
                    name: "read_file".into(),
                    args: json!("{oops"),
                },
            ],
        },
        ModelMessage::Tool {
            tool_call_id: "c1".into(),
            content: "data".into(),
            ok: true,
            images: vec![],
        },
        ModelMessage::Tool {
            tool_call_id: "c2".into(),
            content: "bad args".into(),
            ok: false,
            images: vec![],
        },
    ];
    provider(&mock.url)
        .generate(request(history), CancellationToken::new())
        .await
        .unwrap();

    let seen = mock.seen.lock().unwrap()[0].clone();
    assert!(
        seen.head.starts_with("post /v1/chat/completions "),
        "{}",
        seen.head
    );
    assert!(seen.head.contains("authorization: bearer llm_1_secret"));
    assert_eq!(
        seen.body,
        json!({
            "model": "muse-spark-1.3",
            "max_completion_tokens": 100,
            "messages": [
                {"role": "system", "content": "rules"},
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function",
                     "function": {"name": "read_file", "arguments": "{\"path\":\"a\"}"}},
                    {"id": "c2", "type": "function",
                     "function": {"name": "read_file", "arguments": "{oops"}}
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "data"},
                {"role": "tool", "tool_call_id": "c2", "content": "Error: bad args"}
            ],
            "tools": [{"type": "function", "function": {
                "name": "read_file", "description": "Read a file.",
                "parameters": {"type": "object"}
            }}]
        })
    );
}

#[tokio::test]
async fn pictures_follow_the_last_tool_result_in_a_user_message() {
    let done = || (200, reply(json!({"role": "assistant", "content": "ok"}), "stop"));
    let mock = support::serve(vec![done(), done()]).await;
    let result = |id: &str, images| ModelMessage::Tool {
        tool_call_id: id.into(),
        content: "done".into(),
        ok: true,
        images,
    };
    let image = |kind, data: &[u8]| Image {
        kind,
        data: data.into(),
    };
    let mut history = user();
    history.extend([
        result("c1", vec![image(ImageKind::Png, b"one")]),
        result("c2", vec![]),
        result("c3", vec![image(ImageKind::Jpeg, b"two")]),
    ]);
    for then in [None, Some("go on")] {
        let mut history = history.clone();
        history.extend(then.map(|text| ModelMessage::User {
            content: text.into(),
        }));
        provider(&mock.url)
            .generate(request(history), CancellationToken::new())
            .await
            .unwrap();
    }

    let seen = mock.seen.lock().unwrap();
    let sent = seen[0].body["messages"].as_array().unwrap();
    let roles: Vec<&str> = sent.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "tool", "tool", "tool", "user"]);
    assert_eq!(sent[1]["content"], "done", "the results stay plain text");
    let parts = sent[4]["content"].as_array().unwrap();
    assert_eq!(parts.len(), 4);
    assert!(parts[0]["text"].as_str().unwrap().contains("tool call c1,"));
    assert_eq!(
        parts[1],
        json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,b25l"}})
    );
    assert!(parts[2]["text"].as_str().unwrap().contains("tool call c3,"));
    assert_eq!(parts[3]["image_url"]["url"], "data:image/jpeg;base64,dHdv");

    // What the person says next comes after them, in a message of its own.
    let next = seen[1].body["messages"].as_array().unwrap();
    assert_eq!(next[..5], sent[..], "the same bytes, so the cache still fits");
    assert_eq!(next[5], json!({"role": "user", "content": "go on"}));
}

#[tokio::test]
async fn parses_text_and_usage() {
    let response = call(
        200,
        reply(json!({"role": "assistant", "content": "done"}), "stop"),
    )
    .await
    .unwrap();
    assert_eq!(response.text, "done");
    assert_eq!(response.stop_reason, ModelStopReason::Stop);
    let usage = response.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (25, 19));
    assert_eq!(usage.cached_input_tokens, None);
}

#[tokio::test]
async fn parses_tool_calls_including_malformed_arguments() {
    let message = json!({"role": "assistant", "content": null, "tool_calls": [
        {"id": "a", "type": "function",
         "function": {"name": "read_file", "arguments": "{\"path\": \"x\"}"}},
        {"id": "b", "type": "function", "function": {"name": "read_file", "arguments": "{nope"}}
    ]});
    let response = call(200, reply(message, "tool_calls")).await.unwrap();
    assert_eq!(response.text, "");
    assert_eq!(response.stop_reason, ModelStopReason::ToolCalls);
    assert_eq!(response.tool_calls[0].args, json!({"path": "x"}));
    assert_eq!(response.tool_calls[1].args, json!("{nope"));
}

#[tokio::test]
async fn maps_finish_reasons() {
    for (finish, expected) in [
        ("length", ModelStopReason::MaxTokens),
        ("content_filter", ModelStopReason::ContentFilter),
        ("something_new", ModelStopReason::Error),
    ] {
        let message = json!({"role": "assistant", "content": "x"});
        let response = call(200, reply(message, finish)).await.unwrap();
        assert_eq!(response.stop_reason, expected, "{finish}");
    }
}

#[tokio::test]
async fn maps_errors_without_leaking_the_key() {
    let body = |m: &str| json!({"error": {"message": m, "type": "t"}}).to_string();

    let auth = call(401, body("Unauthorized")).await.unwrap_err();
    assert!(matches!(auth, ProviderError::Auth(_)), "{auth}");
    for status in [429, 500, 503] {
        let error = call(status, body("later")).await.unwrap_err();
        assert!(
            matches!(error, ProviderError::Transient(_)),
            "{status}: {error}"
        );
    }
    // An unknown path returns an empty body.
    let missing = call(404, String::new()).await.unwrap_err();
    assert!(missing.to_string().contains("404"), "{missing}");
    let garbled = call(200, "<html>".into()).await.unwrap_err();
    assert!(matches!(garbled, ProviderError::Other(_)), "{garbled}");
    let empty = call(200, json!({"choices": []}).to_string())
        .await
        .unwrap_err();
    assert!(empty.to_string().contains("no choices"), "{empty}");

    for error in [auth, missing, garbled, empty] {
        assert!(!error.to_string().contains(KEY), "{error}");
    }
}

#[tokio::test]
async fn cancellation_interrupts_a_silent_server() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        canceller.cancel();
    });
    let error = provider(&url)
        .generate(request(user()), cancel)
        .await
        .unwrap_err();
    assert_eq!(error, ProviderError::Cancelled);
}

// --- any provider, not just Meta ---------------------------------------------

#[tokio::test]
async fn the_models_endpoint_is_read_sorted_and_asked_with_the_key() {
    let list = json!({"object": "list", "data": [
        {"id": "zeta"}, {"id": "alpha", "owned_by": "x"}, {"id": "zeta"}
    ]})
    .to_string();
    let mock = support::serve(vec![(200, list)]).await;
    let ids = provider(&mock.url).list_models().await.unwrap();
    assert_eq!(ids, ["alpha", "zeta"]);
    let seen = mock.seen.lock().unwrap()[0].clone();
    assert!(seen.head.starts_with("get /v1/models"), "{}", seen.head);
    assert!(seen.head.contains("authorization: bearer llm_1_secret"));
}

#[tokio::test]
async fn a_rejected_key_on_the_models_endpoint_is_an_auth_error_that_does_not_repeat_it() {
    let mock = support::serve(vec![(401, r#"{"error":{"message":"bad key"}}"#.into())]).await;
    let error = provider(&mock.url).list_models().await.unwrap_err();
    assert!(matches!(error, ProviderError::Auth(_)), "{error:?}");
    assert!(!format!("{error:?}").contains(KEY));
}

#[tokio::test]
async fn a_server_without_a_models_list_or_with_a_strange_one_is_an_error_not_a_panic() {
    for (status, body) in [
        (404, "not found"),
        (200, r#"{"models": []}"#),
        (200, "<html>"),
    ] {
        let mock = support::serve(vec![(status, body.into())]).await;
        assert!(
            provider(&mock.url).list_models().await.is_err(),
            "{status} {body}"
        );
    }
}

#[tokio::test]
async fn a_provider_with_no_key_sends_no_authorization_header() {
    let mock = support::serve(vec![(
        200,
        reply(json!({"role": "assistant", "content": "ok"}), "stop"),
    )])
    .await;
    let local = OpenAiCompatible::new("ollama", &mock.url, None).unwrap();
    assert_eq!(local.id(), "ollama");
    local
        .generate(request(user()), CancellationToken::new())
        .await
        .unwrap();
    let seen = mock.seen.lock().unwrap()[0].clone();
    assert!(!seen.head.contains("authorization"), "{}", seen.head);
}

#[tokio::test]
async fn a_trailing_slash_on_the_base_url_does_not_double_up() {
    let mock = support::serve(vec![(200, json!({"data": []}).to_string())]).await;
    let slashed = format!("{}/", mock.url);
    OpenAiCompatible::new("x", &slashed, None)
        .unwrap()
        .list_models()
        .await
        .unwrap();
    assert!(
        mock.seen.lock().unwrap()[0]
            .head
            .starts_with("get /v1/models ")
    );
}

#[tokio::test]
async fn how_hard_to_think_is_sent_only_when_it_was_chosen() {
    for (effort, sent) in [(Some("xhigh"), json!("xhigh")), (None, Value::Null)] {
        let mock = support::serve(vec![(200, reply(json!({"role": "assistant", "content": "ok"}), "stop"))]).await;
        let asked = ModelRequest { effort: effort.map(str::to_owned), ..request(user()) };
        provider(&mock.url).generate(asked, CancellationToken::new()).await.unwrap();
        assert_eq!(mock.seen.lock().unwrap()[0].body["reasoning_effort"], sent);
    }
}
