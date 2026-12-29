//! Messages sent to a session that is already running (docs/notes/steering.md).
//!
//! The ordering is the point: a queued message must never land between a tool
//! call and its result, because the provider rejects a history where a call is
//! not answered directly.

use std::sync::Arc;
use std::time::Duration;

use forge::agent::events::{ApprovalChoice, EventPayload, StopReason};
use forge::agent::inbox::Inbox;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::providers::provider::{
    GenerateFuture, LlmProvider, ModelMessage, ModelRequest, ProviderCapabilities,
};
use forge::security::permissions::{ApprovalFuture, ApprovalRequest, Approver, PermissionMode};
use forge::session::control::{Request, send, serve};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize, JsonSchema)]
struct NoArgs {}

/// Queues a message while it runs, as a person typing mid-batch would.
struct Types(Inbox, &'static str);

impl TypedTool for Types {
    type Args = NoArgs;
    fn name(&self) -> &'static str {
        "look"
    }
    fn description(&self) -> &'static str {
        "A test tool."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    async fn run(&self, _: NoArgs, _: ToolContext) -> ToolOutcome {
        self.0.push(self.1.into());
        ToolOutcome::success("looked")
    }
}

/// Something that cannot be undone, which work mode asks about.
struct Writes;

impl TypedTool for Writes {
    type Args = NoArgs;
    fn name(&self) -> &'static str {
        "write"
    }
    fn description(&self) -> &'static str {
        "Writes."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::Destructive
    }
    async fn run(&self, _: NoArgs, _: ToolContext) -> ToolOutcome {
        ToolOutcome::success("written")
    }
}

/// What the terminal view does when a person denies with a reason: queue the
/// reason, then deny.
struct DeniesBecause(Inbox, &'static str);

impl Approver for DeniesBecause {
    fn ask(&self, _: ApprovalRequest) -> ApprovalFuture<'_> {
        self.0.push(self.1.into());
        Box::pin(async { ApprovalChoice::Deny })
    }
}

/// Queues a message while the model is replying, then answers from the script.
struct TypesWhileReplying {
    inner: FakeProvider,
    inbox: Inbox,
    text: &'static str,
}

impl LlmProvider for TypesWhileReplying {
    fn id(&self) -> &str {
        "typing"
    }
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }
    fn generate(&self, request: ModelRequest, cancel: CancellationToken) -> GenerateFuture<'_> {
        if self.inner.requests().is_empty() {
            self.inbox.push(self.text.into());
        }
        self.inner.generate(request, cancel)
    }
}

async fn run(runtime: &Runtime) -> (StopReason, MemoryLog) {
    let mut log = MemoryLog::default();
    let (tx, mut rx) = mpsc::channel(1);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let reason = runtime
        .run("go", &mut log, tx, CancellationToken::new())
        .await
        .unwrap();
    (reason, log)
}

fn runtime(provider: Arc<dyn LlmProvider>, registry: ToolRegistry, inbox: &Inbox) -> Runtime {
    Runtime::new(
        provider,
        Arc::new(registry),
        RunConfig::new("fake-1", "/repo".into()),
    )
    .with_inbox(inbox.clone())
}

/// The event trace, one word per event that matters here.
fn trace(log: &MemoryLog) -> Vec<String> {
    log.events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::UserMessage { text } => Some(format!("user:{text}")),
            EventPayload::ToolCall { .. } => Some("call".into()),
            EventPayload::ToolResult { .. } => Some("result".into()),
            EventPayload::AssistantMessage { text, .. } => Some(format!("assistant:{text}")),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_message_typed_during_a_tool_batch_lands_after_the_results() {
    let inbox = Inbox::default();
    let mut registry = ToolRegistry::default();
    registry
        .register(Arc::new(Types(inbox.clone(), "use B instead")))
        .unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("look", json!({})),
        says("switched"),
    ]));
    let (reason, log) = run(&runtime(provider.clone(), registry, &inbox)).await;

    assert_eq!(reason, StopReason::FinalResponse);
    assert_eq!(
        trace(&log),
        [
            "user:go",
            "call",
            "result",
            "user:use B instead",
            "assistant:switched"
        ]
    );

    // What the model is sent: the call is answered directly, then the message.
    let second = &provider.requests()[1].messages;
    let kinds: Vec<&str> = second
        .iter()
        .map(|m| match m {
            ModelMessage::System { .. } => "system",
            ModelMessage::User { .. } => "user",
            ModelMessage::Assistant { .. } => "assistant",
            ModelMessage::Tool { .. } => "tool",
        })
        .collect();
    assert_eq!(kinds, ["system", "user", "assistant", "tool", "user"]);
}

#[tokio::test]
async fn a_denial_with_a_reason_shows_the_model_the_refusal_and_then_the_reason() {
    let inbox = Inbox::default();
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(Writes)).unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("write", json!({})),
        says("ok, doing it that way"),
    ]));
    let mut config = RunConfig::new("fake-1", "/repo".into());
    config.mode = PermissionMode::Work;
    let runtime = Runtime::new(provider.clone(), Arc::new(registry), config)
        .with_approver(Arc::new(DeniesBecause(
            inbox.clone(),
            "edit it by hand instead",
        )))
        .with_inbox(inbox);
    let (reason, log) = run(&runtime).await;

    assert_eq!(reason, StopReason::FinalResponse);
    assert_eq!(
        trace(&log),
        [
            "user:go",
            "call",
            "result",
            "user:edit it by hand instead",
            "assistant:ok, doing it that way"
        ]
    );
    // The result says it was refused, and the reason follows as the user's words.
    let second = &provider.requests()[1].messages;
    assert!(matches!(
        &second[3],
        ModelMessage::Tool { ok: false, content, .. } if content.contains("declined")
    ));
    assert!(matches!(
        &second[4],
        ModelMessage::User { content } if content == "edit it by hand instead"
    ));
}

#[tokio::test]
async fn a_message_typed_during_the_final_answer_starts_another_turn() {
    let inbox = Inbox::default();
    let provider = Arc::new(TypesWhileReplying {
        inner: FakeProvider::new(vec![says("first answer"), says("second answer")]),
        inbox: inbox.clone(),
        text: "wait, also check C",
    });
    let (reason, log) = run(&runtime(provider, ToolRegistry::default(), &inbox)).await;

    assert_eq!(reason, StopReason::FinalResponse);
    assert_eq!(
        trace(&log),
        [
            "user:go",
            "assistant:first answer",
            "user:wait, also check C",
            "assistant:second answer"
        ]
    );
}

#[tokio::test]
async fn several_messages_arrive_in_the_order_they_were_sent_and_blank_ones_do_not() {
    let inbox = Inbox::default();
    for text in ["one", "  ", "two", ""] {
        inbox.push(text.into());
    }
    let provider = Arc::new(FakeProvider::new(vec![says("ok")]));
    let (_, log) = run(&runtime(provider, ToolRegistry::default(), &inbox)).await;
    assert_eq!(
        trace(&log),
        ["user:go", "user:one", "user:two", "assistant:ok"]
    );
}

#[tokio::test]
async fn a_message_sent_over_the_socket_reaches_the_inbox_and_cancel_empties_it() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let (server, _approver) = serve(dir.path(), "s1", cancel.clone()).unwrap();
    let inbox = server.inbox();

    let say = |text: &str| Request::Say { text: text.into() };
    send(dir.path(), "s1", &say("hello")).await.unwrap();
    wait_until(|| !inbox.is_empty()).await;
    assert_eq!(inbox.drain(), ["hello"]);

    send(dir.path(), "s1", &say("never mind")).await.unwrap();
    wait_until(|| !inbox.is_empty()).await;
    send(dir.path(), "s1", &Request::Cancel).await.unwrap();
    wait_until(|| cancel.is_cancelled()).await;
    assert!(inbox.is_empty(), "typed for a run that was cancelled");
}

#[tokio::test]
async fn a_message_of_a_hundred_thousand_words_arrives_whole_and_one_too_big_is_refused_loudly() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    let inbox = server.inbox();
    // About 100,000 words, with line breaks and quotes that JSON must escape.
    let long = "word \"quoted\"\n".repeat(50_000);
    assert!(long.len() > 600_000);
    send(dir.path(), "s1", &Request::Say { text: long.clone() })
        .await
        .unwrap();
    wait_until(|| !inbox.is_empty()).await;
    assert_eq!(inbox.drain(), [long]);

    // Past the limit: an error the person can read, not a vanished message.
    let huge = "x".repeat(17 * 1024 * 1024);
    let error = send(dir.path(), "s1", &Request::Say { text: huge })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("takes at most 16 MB"), "{error}");
    assert!(inbox.is_empty());
}

async fn wait_until(mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out");
}
