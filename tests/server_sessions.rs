//! Server-hosted agent loops (ticket #4): the loop runs as a task inside the
//! per-user server behind a catch boundary. Every test drives a real server
//! with a real client and a fake provider. No mocked sockets.

use std::sync::Arc;
use std::time::Duration;

use forge::agent::events::{Event, EventPayload, StopReason};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::providers::provider::{
    GenerateFuture, LlmProvider, ModelRequest, ProviderCapabilities, ProviderError,
};
use forge::server::{Client, serve_with_fake};
use forge::server_sessions::StartParams;

fn params(prompt: &str, resume: Option<String>, model: Option<String>, cwd: &str) -> StartParams {
    StartParams {
        prompt: prompt.into(),
        resume,
        model,
        mode: None,
        context_window: None,
        cwd: cwd.into(),
        base_url: None,
        // Ticket #7 added the pane-tools binding; these older tests run
        // spaceless, with the file tools only.
        space: None,
    }
}
use serde_json::json;
use tokio_util::sync::CancellationToken;

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Poll `subscribe` until the run ends, returning every event seen.
async fn follow(client: &Client, session: &str) -> Vec<Event> {
    let mut seen = Vec::new();
    within("run to end", async {
        loop {
            let (events, done) = client.subscribe(session, seen.len() as u64).await.unwrap();
            seen.extend(events);
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    seen
}

fn types(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .map(|e| {
            serde_json::to_value(e).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn headless_prompt_has_the_same_event_trace_as_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("read_file", json!({"path": "a"})),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());

    let session = client
        .start_session(params("go", None, None, "/repo"))
        .await
        .unwrap();
    let events = follow(&client, &session).await;

    // The trace is the thing being taught: same order as `agent_loop::normal_run`.
    eprintln!("trace: {}", types(&events).join(" "));
    assert_eq!(
        types(&events),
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
    let end = events.last().unwrap();
    assert!(matches!(
        &end.payload,
        EventPayload::RunEnd {
            reason: StopReason::FinalResponse
        }
    ));

    // The log on disk holds the durable events, one per line.
    let log = std::fs::read_to_string(dir.path().join("sessions").join(format!("{session}.jsonl")))
        .unwrap();
    assert!(log.lines().count() >= 7, "one event per line:\n{log}");
    assert!(log.contains("\"run.start\""));
    assert!(log.contains("\"run.end\""));
}

#[tokio::test]
async fn a_panicking_loop_is_an_error_and_the_server_keeps_going() {
    let dir = tempfile::tempdir().unwrap();
    // `model == "panic"` panics; anything else answers.
    let provider = Arc::new(RoutingFake::new());
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());

    let bad = client
        .start_session(params("blow up", None, Some("panic".into()), "/repo"))
        .await
        .unwrap();
    let events = follow(&client, &bad).await;
    eprintln!("panic trace: {}", types(&events).join(" "));
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.payload, EventPayload::Error { .. }))
    );
    assert!(matches!(
        &events.last().unwrap().payload,
        EventPayload::RunEnd {
            reason: StopReason::Error
        }
    ));

    // The server and its shells still work, and another loop still finishes.
    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    client
        .send_input(&space, &pane, "echo alive\n")
        .await
        .unwrap();

    let good = client
        .start_session(params("go", None, Some("ok".into()), "/repo"))
        .await
        .unwrap();
    let events = follow(&client, &good).await;
    assert!(matches!(
        &events.last().unwrap().payload,
        EventPayload::RunEnd {
            reason: StopReason::FinalResponse
        }
    ));
}

/// Routes by model name so one server can host a panicking loop and a good one.
struct RoutingFake;
impl RoutingFake {
    fn new() -> Self {
        Self
    }
}
impl LlmProvider for RoutingFake {
    fn id(&self) -> &str {
        "fake"
    }
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }
    fn generate(&self, request: ModelRequest, cancel: CancellationToken) -> GenerateFuture<'_> {
        Box::pin(async move {
            if request.model == "panic" {
                panic!("boom");
            }
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            Ok(forge::providers::provider::ModelResponse {
                text: "ok".into(),
                tool_calls: vec![],
                stop_reason: forge::providers::provider::ModelStopReason::Stop,
                usage: None,
            })
        })
    }
}

#[tokio::test]
async fn approvals_messages_cancel_and_list_work_against_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("bash", json!({"command": "touch ran-marker"})),
        says("ran it"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());

    let session = client
        .start_session(params("run it", None, None, dir.path().to_str().unwrap()))
        .await
        .unwrap();

    // Waiting for approval shows up in the list.
    within("approval to appear", async {
        loop {
            let sessions = client.list_sessions().await.unwrap();
            let listed = sessions.iter().find(|s| s.id == session).unwrap();
            if listed.state == "waiting_approval" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;

    // Answering from another connection lets the run finish.
    let (events, _) = client.subscribe(&session, 0).await.unwrap();
    let need = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ApprovalRequired { id, .. } => Some(id.clone()),
            _ => None,
        })
        .next()
        .expect("an approval question");
    client.approve_session(&session, &need, true).await.unwrap();
    let events = follow(&client, &session).await;
    assert!(matches!(
        &events.last().unwrap().payload,
        EventPayload::RunEnd {
            reason: StopReason::FinalResponse
        }
    ));

    // Cancelling a waiting run ends it as cancelled.
    let provider = Arc::new(FakeProvider::new(vec![calls_tool(
        "bash",
        json!({"command": "touch never"}),
    )]));
    let dir2 = tempfile::tempdir().unwrap();
    let _server2 = serve_with_fake(dir2.path(), provider).unwrap();
    let client2 = Client::new(dir2.path());
    let waiting = client2
        .start_session(params("run it", None, None, dir2.path().to_str().unwrap()))
        .await
        .unwrap();
    within("approval to appear", async {
        loop {
            let (events, _) = client2.subscribe(&waiting, 0).await.unwrap();
            if events
                .iter()
                .any(|e| matches!(&e.payload, EventPayload::ApprovalRequired { .. }))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    client2.cancel_session(&waiting).await.unwrap();
    let events = follow(&client2, &waiting).await;
    let end = events.last().unwrap();
    assert!(matches!(
        &end.payload,
        EventPayload::RunEnd {
            reason: StopReason::Cancelled
        }
    ));
    let sessions = client2.list_sessions().await.unwrap();
    assert_eq!(
        sessions.iter().find(|s| s.id == waiting).unwrap().state,
        "cancelled"
    );
}

#[tokio::test]
async fn resume_appends_to_the_same_log() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![says("first"), says("second")]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());

    let session = client
        .start_session(params("first question", None, None, "/repo"))
        .await
        .unwrap();
    follow(&client, &session).await;

    let same = client
        .start_session(params(
            "second question",
            Some(session.clone()),
            None,
            "/repo",
        ))
        .await
        .unwrap();
    assert_eq!(same, session);
    let events = follow(&client, &same).await;
    let starts = events
        .iter()
        .filter(|e| matches!(&e.payload, EventPayload::RunStart { .. }))
        .count();
    assert_eq!(starts, 2, "one session, two runs");
    // The full history is still there for the model to read.
    let text = serde_json::to_string(&events).unwrap();
    assert!(text.contains("first question") && text.contains("second question"));
}

#[tokio::test]
async fn saying_something_mid_run_arrives_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("bash", json!({"command": "echo hi"})),
        says("after"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());

    let session = client
        .start_session(params("go", None, None, dir.path().to_str().unwrap()))
        .await
        .unwrap();
    // The loop pauses at the approval gate, so the message below lands
    // mid-run instead of racing a one-turn script.
    within("approval to appear", async {
        loop {
            let (events, _) = client.subscribe(&session, 0).await.unwrap();
            if events
                .iter()
                .any(|e| matches!(&e.payload, EventPayload::ApprovalRequired { .. }))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    client.say_session(&session, "and more").await.unwrap();
    let (events, _) = client.subscribe(&session, 0).await.unwrap();
    let need = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ApprovalRequired { id, .. } => Some(id.clone()),
            _ => None,
        })
        .next()
        .expect("an approval question");
    client.approve_session(&session, &need, true).await.unwrap();
    let events = follow(&client, &session).await;
    let users: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::UserMessage { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(users.contains(&"go".to_owned()), "{users:?}");
    assert!(users.contains(&"and more".to_owned()), "{users:?}");
}
