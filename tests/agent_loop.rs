use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use forge::agent::events::{Event, EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, calls_tools, says};
use forge::providers::provider::{
    GenerateFuture, LlmProvider, ModelMessage, ModelRequest, ModelStopReason, ProviderCapabilities,
    ProviderError,
};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize, JsonSchema)]
struct NoArgs {
    note: Option<String>,
}

/// Echoes its note. Can cancel the run or claim a dangerous risk level.
struct Probe {
    name: &'static str,
    risk: ToolRisk,
    cancel: Option<CancellationToken>,
    ran: Arc<AtomicBool>,
}

impl TypedTool for Probe {
    type Args = NoArgs;
    fn name(&self) -> &'static str {
        self.name
    }
    fn description(&self) -> &'static str {
        "A test tool."
    }
    fn risk(&self) -> ToolRisk {
        self.risk
    }
    async fn run(&self, args: NoArgs, _ctx: ToolContext) -> ToolOutcome {
        self.ran.store(true, Ordering::SeqCst);
        if let Some(token) = &self.cancel {
            token.cancel();
        }
        ToolOutcome::success(args.note.unwrap_or_else(|| "ran".into()))
    }
}

fn probe(name: &'static str, risk: ToolRisk, cancel: Option<CancellationToken>) -> Arc<Probe> {
    Arc::new(Probe {
        name,
        risk,
        cancel,
        ran: Arc::default(),
    })
}

fn runtime(provider: Arc<dyn LlmProvider>, tools: Vec<Arc<Probe>>) -> Runtime {
    let mut registry = ToolRegistry::default();
    for tool in tools {
        registry.register(tool).unwrap();
    }
    Runtime::new(
        provider,
        Arc::new(registry),
        RunConfig::new("fake-1", PathBuf::from("/repo")),
    )
}

fn look() -> Arc<Probe> {
    probe("look", ToolRisk::ReadOnly, None)
}

/// Run to completion with a renderer that drains everything.
async fn run(runtime: &Runtime, cancel: CancellationToken) -> (StopReason, MemoryLog, Vec<Event>) {
    let mut log = MemoryLog::default();
    let (tx, mut rx) = mpsc::channel(1);
    let renderer = tokio::spawn(async move {
        let mut seen = Vec::new();
        while let Some(event) = rx.recv().await {
            seen.push(event);
        }
        seen
    });
    let reason = runtime.run("go", &mut log, tx, cancel).await.unwrap();
    (reason, log, renderer.await.unwrap())
}

async fn run_script(script: Vec<FakeTurn>) -> (StopReason, MemoryLog) {
    let runtime = runtime(Arc::new(FakeProvider::new(script)), vec![look()]);
    let (reason, log, _) = run(&runtime, CancellationToken::new()).await;
    (reason, log)
}

fn types(log: &MemoryLog) -> Vec<String> {
    log.events()
        .iter()
        .map(|e| {
            serde_json::to_value(e).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// `(id, ok, output or error)` of every tool result.
fn results(log: &MemoryLog) -> Vec<(String, bool, String)> {
    log.events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolResult {
                id,
                ok,
                output,
                error,
                ..
            } => Some((
                id.clone(),
                *ok,
                output.clone().or_else(|| error.clone()).unwrap_or_default(),
            )),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn normal_run() {
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("look", json!({"note": "found"})),
        says("done"),
    ]));
    let runtime = runtime(provider.clone(), vec![look()]);
    let (reason, log, rendered) = run(&runtime, CancellationToken::new()).await;

    assert_eq!(reason, StopReason::FinalResponse);
    assert_eq!(
        types(&log),
        [
            "run.start",
            "user.message",
            "usage",
            "tool.call",
            "tool.result",
            "usage",
            "assistant.message",
            "run.end"
        ]
    );
    assert_eq!(rendered, log.events());
    let seqs: Vec<u64> = log.events().iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (0..8).collect::<Vec<_>>());

    // The second request shows the model its own call and the result.
    let sent = &provider.requests()[1].messages;
    assert!(matches!(sent[0], ModelMessage::System { .. }));
    assert!(matches!(sent[1], ModelMessage::User { .. }));
    let ModelMessage::Assistant { tool_calls, .. } = &sent[2] else {
        panic!("expected assistant, got {:?}", sent[2]);
    };
    assert_eq!(tool_calls[0].name, "look");
    assert!(matches!(
        &sent[3],
        ModelMessage::Tool { content, ok: true, tool_call_id, .. }
            if content == "found" && tool_call_id == "call_1"
    ));
    assert_eq!(provider.requests()[0].tools[0].name, "look");
}

#[tokio::test]
async fn calls_from_one_turn_share_one_assistant_message() {
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tools([("look", json!({})), ("look", json!({}))]),
        says("done"),
    ]));
    let runtime = runtime(provider.clone(), vec![look()]);
    run(&runtime, CancellationToken::new()).await;

    let shape: Vec<usize> = provider.requests()[1]
        .messages
        .iter()
        .filter_map(|m| match m {
            ModelMessage::Assistant { tool_calls, .. } => Some(tool_calls.len()),
            _ => None,
        })
        .collect();
    assert_eq!(shape, [2]);
}

#[tokio::test]
async fn unknown_tool() {
    let (reason, log) = run_script(vec![calls_tool("teleport", json!({})), says("ok")]).await;
    assert_eq!(reason, StopReason::FinalResponse);
    let (_, ok, message) = results(&log).remove(0);
    assert!(!ok);
    assert!(message.contains("Unknown tool \"teleport\""), "{message}");
    assert!(
        message.contains("look"),
        "should list real tools: {message}"
    );
}

#[tokio::test]
async fn invalid_arguments() {
    let (reason, log) = run_script(vec![calls_tool("look", json!({"note": 5})), says("ok")]).await;
    assert_eq!(reason, StopReason::FinalResponse);
    assert!(results(&log)[0].2.contains("Invalid arguments for look"));
}

#[tokio::test]
async fn denied_tool() {
    let nuke = probe("nuke", ToolRisk::Destructive, None);
    let ran = nuke.ran.clone();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("nuke", json!({})),
        says("ok"),
    ]));
    let (_, log, _) = run(&runtime(provider, vec![nuke]), CancellationToken::new()).await;

    assert!(results(&log)[0].2.contains("Permission denied"));
    assert!(!ran.load(Ordering::SeqCst), "denied tool ran");
}

#[tokio::test]
async fn max_turns() {
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("look", json!({})),
        calls_tool("look", json!({})),
        says("never"),
    ]));
    let mut runtime = runtime(provider.clone(), vec![look()]);
    runtime.config.max_turns = 2;
    let (reason, log, _) = run(&runtime, CancellationToken::new()).await;

    assert_eq!(reason, StopReason::MaxTurns);
    assert_eq!(provider.requests().len(), 2);
    assert_eq!(types(&log).last().unwrap(), "run.end");
}

#[tokio::test]
async fn max_tool_calls() {
    let provider = Arc::new(FakeProvider::new(vec![calls_tools([
        ("look", json!({})),
        ("look", json!({})),
        ("look", json!({})),
    ])]));
    let mut runtime = runtime(provider, vec![look()]);
    runtime.config.max_tool_calls = 1;
    let (reason, log, _) = run(&runtime, CancellationToken::new()).await;

    assert_eq!(reason, StopReason::MaxToolCalls);
    let ok: Vec<bool> = results(&log).iter().map(|r| r.1).collect();
    assert_eq!(ok, [true, false, false]);
}

#[tokio::test]
async fn provider_error() {
    let provider =
        Arc::new(FakeProvider::new(vec![]).failing_with(ProviderError::Auth("bad key".into())));
    let (reason, log, _) = run(&runtime(provider, vec![]), CancellationToken::new()).await;

    assert_eq!(reason, StopReason::Error);
    assert_eq!(
        types(&log),
        ["run.start", "user.message", "error", "run.end"]
    );
}

#[tokio::test]
async fn max_tokens_reply_is_an_error() {
    let cut_off = FakeTurn {
        stop_reason: Some(ModelStopReason::MaxTokens),
        ..says("half a sent")
    };
    let (reason, log) = run_script(vec![cut_off]).await;
    assert_eq!(reason, StopReason::Error);
    assert!(log.events().iter().any(|e| matches!(
        &e.payload,
        EventPayload::AssistantMessage {
            is_final: false,
            ..
        }
    )));
}

#[tokio::test]
async fn truncated_tool_calls_are_failed_not_run() {
    let tool = look();
    let ran = tool.ran.clone();
    let cut_off = FakeTurn {
        stop_reason: Some(ModelStopReason::MaxTokens),
        ..calls_tool("look", json!({}))
    };
    let provider = Arc::new(FakeProvider::new(vec![cut_off, says("retrying")]));
    let (reason, log, _) = run(&runtime(provider, vec![tool]), CancellationToken::new()).await;

    assert_eq!(reason, StopReason::FinalResponse);
    assert!(results(&log)[0].2.contains("cut off"));
    assert!(!ran.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cancel_mid_batch_still_answers_every_call() {
    let cancel = CancellationToken::new();
    let stop = probe("stop", ToolRisk::ReadOnly, Some(cancel.clone()));
    let after = look();
    let ran = after.ran.clone();
    let provider = Arc::new(FakeProvider::new(vec![calls_tools([
        ("stop", json!({})),
        ("look", json!({})),
        ("look", json!({})),
    ])]));
    let (reason, log, _) = run(&runtime(provider, vec![stop, after]), cancel).await;

    assert_eq!(reason, StopReason::Cancelled);
    assert_eq!(
        types(&log),
        [
            "run.start",
            "user.message",
            "usage",
            "tool.call",
            "tool.result",
            "tool.call",
            "tool.result",
            "tool.call",
            "tool.result",
            "run.end"
        ]
    );
    assert!(results(&log)[1].2.contains("cancelled"));
    assert!(!ran.load(Ordering::SeqCst), "ran after cancellation");
}

#[tokio::test]
async fn duplicate_call_ids_each_get_a_result() {
    let mut turn = calls_tools([("look", json!({})), ("look", json!({}))]);
    for call in &mut turn.tool_calls {
        call.id = "same".into();
    }
    let (_, log) = run_script(vec![turn, says("ok")]).await;
    assert_eq!(results(&log).len(), 2);
}

#[tokio::test]
async fn hanging_provider_can_be_cancelled() {
    struct Hangs(CancellationToken);
    impl LlmProvider for Hangs {
        fn id(&self) -> &str {
            "hangs"
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        /// Cancels itself, then ignores the token like a badly written adapter.
        fn generate(&self, _: ModelRequest, _: CancellationToken) -> GenerateFuture<'_> {
            self.0.cancel();
            Box::pin(std::future::pending())
        }
    }
    let cancel = CancellationToken::new();
    let runtime = runtime(Arc::new(Hangs(cancel.clone())), vec![]);
    let (reason, _, _) = run(&runtime, cancel).await;
    assert_eq!(reason, StopReason::Cancelled);
}

#[tokio::test]
async fn hung_renderer_does_not_block_cancellation() {
    let runtime = runtime(Arc::new(FakeProvider::new(vec![says("hi")])), vec![]);
    let mut log = MemoryLog::default();
    let cancel = CancellationToken::new();
    // Held open and never read.
    let (tx, _rx) = mpsc::channel(1);
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        canceller.cancel();
    });

    let run = runtime.run("go", &mut log, tx, cancel);
    tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("blocked on the renderer")
        .unwrap();
    assert_eq!(types(&log).last().unwrap(), "run.end");
}
