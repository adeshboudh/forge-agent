use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, calls_tools, says};
use forge::providers::provider::{
    LlmProvider, ModelMessage, ModelRequest, ModelStopReason, ProviderCapabilities, ProviderError,
};
use forge::tools::registry::ToolSchema;
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn request() -> ModelRequest {
    ModelRequest {
        messages: vec![ModelMessage::User {
            content: "hi".into(),
        }],
        tools: vec![],
        model: "fake-1".into(),
        max_tokens: None,
        effort: None,
    }
}

async fn generate(
    provider: &FakeProvider,
) -> Result<forge::providers::provider::ModelResponse, ProviderError> {
    provider.generate(request(), CancellationToken::new()).await
}

#[tokio::test]
async fn returns_scripted_turns_in_order() {
    let provider = FakeProvider::new(vec![
        calls_tool("read_file", json!({"path": "a.ts"})),
        says("Done."),
    ]);

    let first = generate(&provider).await.unwrap();
    assert_eq!(first.stop_reason, ModelStopReason::ToolCalls);
    assert_eq!(first.tool_calls[0].name, "read_file");
    assert_eq!(first.tool_calls[0].args, json!({"path": "a.ts"}));

    let second = generate(&provider).await.unwrap();
    assert_eq!(second.stop_reason, ModelStopReason::Stop);
    assert_eq!(second.text, "Done.");
    assert!(second.tool_calls.is_empty());
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn generates_distinct_ids_and_keeps_explicit_ones() {
    let mut explicit = calls_tool("grep", json!({}));
    explicit.tool_calls[0].id = "t1".into();
    let provider = FakeProvider::new(vec![
        calls_tools([("grep", json!({"q": "a"})), ("grep", json!({"q": "b"}))]),
        explicit,
    ]);

    let ids: Vec<String> = generate(&provider)
        .await
        .unwrap()
        .tool_calls
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(ids, ["call_1", "call_2"]);
    assert_eq!(generate(&provider).await.unwrap().tool_calls[0].id, "t1");
}

#[tokio::test]
async fn records_every_request() {
    let provider = FakeProvider::new(vec![says("ok")]);
    let mut sent = request();
    sent.messages.insert(
        0,
        ModelMessage::System {
            content: "You are forge.".into(),
        },
    );
    sent.tools.push(ToolSchema {
        name: "read_file".into(),
        description: "Read a file.".into(),
        parameters: json!({"type": "object"}),
    });

    provider
        .generate(sent.clone(), CancellationToken::new())
        .await
        .unwrap();

    // What was *sent* matters: a context builder that drops the system prompt
    // would still pass every assertion about the reply.
    assert_eq!(provider.requests(), vec![sent]);
}

#[tokio::test]
async fn running_past_the_script_fails_loudly() {
    let provider = FakeProvider::new(vec![says("only one turn")]);
    generate(&provider).await.unwrap();
    let error = generate(&provider).await.unwrap_err();
    assert!(error.to_string().contains("script exhausted"), "{error}");
}

#[tokio::test]
async fn stop_reason_is_inferred_and_can_be_overridden() {
    let cut_off = FakeTurn {
        stop_reason: Some(ModelStopReason::MaxTokens),
        ..says("half a sent")
    };
    let provider = FakeProvider::new(vec![FakeTurn::default(), cut_off]);
    assert_eq!(
        generate(&provider).await.unwrap().stop_reason,
        ModelStopReason::Stop
    );
    assert_eq!(
        generate(&provider).await.unwrap().stop_reason,
        ModelStopReason::MaxTokens
    );
}

#[tokio::test]
async fn cancellation_does_not_consume_a_turn() {
    let provider = FakeProvider::new(vec![says("never reached")]);
    let cancel = CancellationToken::new();
    cancel.cancel();

    let error = provider.generate(request(), cancel).await.unwrap_err();
    assert_eq!(error, ProviderError::Cancelled);
    assert_eq!(provider.remaining(), 1);
}

#[tokio::test]
async fn injected_failures_reach_the_caller() {
    let failure = ProviderError::Transient("502 Bad Gateway".into());
    let provider = FakeProvider::new(vec![says("unused")]).failing_with(failure.clone());
    assert_eq!(generate(&provider).await.unwrap_err(), failure);
}

#[test]
fn capabilities_are_overridable() {
    let provider = FakeProvider::new(vec![]).with_capabilities(ProviderCapabilities {
        tool_calling: false,
        ..Default::default()
    });
    assert!(!provider.capabilities().tool_calling);
}

/// The runtime will hold providers as trait objects, so this must compile.
#[test]
fn the_trait_is_object_safe() {
    let provider: Box<dyn LlmProvider> = Box::new(FakeProvider::new(vec![]));
    assert_eq!(provider.id(), "fake");
}
