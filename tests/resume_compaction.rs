//! Resume and compaction together: a session closed and reopened from disk
//! must send what it would have sent had it never stopped.

use std::path::Path;
use std::sync::Arc;

use forge::agent::compaction::{CompactionConfig, PrunePolicy};
use forge::agent::context::{CHECKPOINT_PREFIX, PRUNED_STUB};
use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, says};
use forge::providers::provider::{ModelMessage, ModelRequest, ModelUsage};
use forge::session::EventLog;
use forge::session::store::JsonlSession;
use forge::tools::read_file::ReadFile;
use forge::tools::registry::ToolRegistry;
use forge::tools::todo_write::TodoWrite;
use serde_json::json;

fn usage(input_tokens: u64) -> Option<ModelUsage> {
    Some(ModelUsage {
        input_tokens,
        ..Default::default()
    })
}

fn todo(content: &str, input_tokens: u64) -> FakeTurn {
    FakeTurn {
        usage: usage(input_tokens),
        ..calls_tool(
            "todo_write",
            json!({"items": [{"id": "1", "content": content, "status": "pending"}]}),
        )
    }
}

fn read(path: &str, input_tokens: u64) -> FakeTurn {
    FakeTurn {
        usage: usage(input_tokens),
        ..calls_tool("read_file", json!({ "path": path }))
    }
}

/// One process's worth of work on session `s1`: open (or create) it, run, and
/// let go of it, which releases the lock as a dead process would.
async fn process(
    sessions: &Path,
    workspace: &Path,
    create: bool,
    input: &str,
    script: Vec<FakeTurn>,
) -> (Vec<ModelRequest>, Vec<EventPayload>) {
    let provider = Arc::new(FakeProvider::new(script));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(TodoWrite)).unwrap();
    registry.register(Arc::new(ReadFile)).unwrap();
    let mut config = RunConfig::new("fake-1", workspace.to_path_buf());
    config.compaction = Some(CompactionConfig {
        context_window: 10_000,
        policy: PrunePolicy {
            keep_recent_tokens: 10,
            clear_at_least: 0,
        },
    });
    let runtime = Runtime::new(provider.clone(), Arc::new(registry), config);
    let mut session = if create {
        JsonlSession::create(sessions, "s1").unwrap()
    } else {
        JsonlSession::open(sessions, "s1").unwrap()
    };
    let (sender, _) = tokio::sync::mpsc::channel(1);
    runtime
        .run(input, &mut session, sender, Default::default())
        .await
        .unwrap();
    let events = session.events().iter().map(|e| e.payload.clone()).collect();
    (provider.requests(), events)
}

fn count(events: &[EventPayload], is: fn(&EventPayload) -> bool) -> usize {
    events.iter().filter(|e| is(e)).count()
}

fn is_checkpoint(e: &EventPayload) -> bool {
    matches!(e, EventPayload::ContextCheckpoint { .. })
}

fn text(request: &ModelRequest) -> String {
    format!("{:?}", request.messages)
}

#[tokio::test]
async fn a_resumed_session_sends_its_checkpoint_not_the_turns_it_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");

    // Turn 1 is summarized once turn 2 reports a nearly full window.
    let first = vec![
        todo("EARLY-MARKER", 1_000),
        todo("LATE-MARKER", 8_000),
        says("THE SUMMARY"),
        says("done"),
    ];
    let (_, events) = process(&sessions, dir.path(), true, "start", first).await;
    assert_eq!(count(&events, is_checkpoint), 1);

    let (requests, events) =
        process(&sessions, dir.path(), false, "carry on", vec![says("ok")]).await;
    let sent = text(&requests[0]);

    assert!(
        matches!(&requests[0].messages[1], ModelMessage::User { content }
            if content.starts_with(CHECKPOINT_PREFIX) && content.contains("THE SUMMARY"))
    );
    assert!(!sent.contains("EARLY-MARKER"), "a replaced turn came back");
    assert!(sent.contains("LATE-MARKER") && sent.contains("carry on"));
    assert_eq!(
        count(&events, is_checkpoint),
        1,
        "resume must not summarize again"
    );
}

#[tokio::test]
async fn pruned_results_stay_pruned_after_a_resume() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.path().join(name), format!("{name}\n").repeat(800)).unwrap();
    }
    let first = vec![
        read("a.txt", 1_000),
        read("b.txt", 2_000),
        read("c.txt", 8_000),
        says("done"),
    ];
    process(&sessions, dir.path(), true, "start", first).await;

    let (requests, _) = process(&sessions, dir.path(), false, "more", vec![says("ok")]).await;
    let stubs = requests[0]
        .messages
        .iter()
        .filter(|m| matches!(m, ModelMessage::Tool { content, .. } if content == PRUNED_STUB))
        .count();
    assert_eq!(stubs, 2, "a and b were pruned before the stop");
}

#[tokio::test]
async fn a_session_that_stopped_full_is_compacted_before_its_first_request() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    // A completed turn, then a final answer that reports a nearly full window.
    // Compaction needs a turn older than the recent tail: a history that is all
    // tail, however full, has nothing to summarize.
    let full = FakeTurn {
        usage: usage(8_000),
        ..says("done")
    };
    let first = vec![todo("step", 1_000), full];
    process(&sessions, dir.path(), true, "first question", first).await;

    // The 8000 is in the log, so the next process knows without asking.
    let (requests, events) = process(
        &sessions,
        dir.path(),
        false,
        "carry on",
        vec![says("THE SUMMARY"), says("ok")],
    )
    .await;

    assert!(
        requests[0].tools.is_empty(),
        "the first call is the summary"
    );
    assert!(text(&requests[0]).contains("first question"));
    assert!(text(&requests[1]).contains("THE SUMMARY"));
    assert_eq!(count(&events, is_checkpoint), 1);
}
