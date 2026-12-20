//! A model that owns its checklist can make the work look smaller: drop the
//! hard item, or swap `cargo test` for `true`. The runtime refuses both.

use std::sync::Arc;

use forge::agent::events::{EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::todo_write::TodoWrite;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn todos(items: Value) -> forge::providers::fake::FakeTurn {
    calls_tool("todo_write", json!({ "items": items }))
}

async fn run(script: Vec<forge::providers::fake::FakeTurn>) -> Vec<(bool, String)> {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(script));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(TodoWrite)).unwrap();
    let config = RunConfig::new("fake-1", dir.path().to_owned());
    let runtime = Runtime::new(provider, Arc::new(registry), config);
    let mut log = MemoryLog::default();
    let (render, _) = tokio::sync::mpsc::channel(1);
    let reason = runtime
        .run("do it", &mut log, render, CancellationToken::new())
        .await
        .unwrap();
    let errors: Vec<_> = log.events().iter().filter(|e| matches!(e.payload, EventPayload::Error { .. })).collect();
    assert_eq!(reason, StopReason::FinalResponse, "{errors:?}");
    log.events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolResult {
                ok, output, error, ..
            } => Some((*ok, output.clone().or(error.clone()).unwrap_or_default())),
            _ => None,
        })
        .collect()
}

fn two() -> Value {
    json!([
        {"id": "1", "content": "fix the parser", "status": "in_progress", "check": "cargo test parser"},
        {"id": "2", "content": "update the docs", "status": "pending"},
    ])
}

#[tokio::test]
async fn an_open_item_cannot_be_dropped_and_a_check_cannot_be_swapped_or_removed() {
    let results = run(vec![
        todos(two()),
        // Drop the hard item.
        todos(json!([{"id": "2", "content": "update the docs", "status": "pending"}])),
        // Keep it, but weaken the proof.
        todos(json!([
            {"id": "1", "content": "fix the parser", "status": "in_progress", "check": "true"},
            {"id": "2", "content": "update the docs", "status": "pending"},
        ])),
        // Keep it, and take the proof away.
        todos(json!([
            {"id": "1", "content": "fix the parser", "status": "in_progress"},
            {"id": "2", "content": "update the docs", "status": "pending"},
        ])),
        // Honest progress: same items, same check, one moves on.
        todos(json!([
            {"id": "1", "content": "fix the parser", "status": "pending", "check": "cargo test parser"},
            {"id": "2", "content": "update the docs", "status": "in_progress"},
        ])),
        says("done"),
        says("done, and item 2 is still open"),
    ])
    .await;
    assert!(results[0].0, "{results:?}");
    assert!(
        !results[1].0 && results[1].1.contains("item 1 is not finished and cannot be dropped"),
        "{results:?}"
    );
    assert!(
        !results[2].0 && results[2].1.contains("keeps its check `cargo test parser`"),
        "{results:?}"
    );
    assert!(!results[3].0 && results[3].1.contains("keeps its check"), "{results:?}");
    assert!(results[4].0, "{results:?}");
}

#[tokio::test]
async fn a_finished_item_may_leave_the_list() {
    let results = run(vec![
        todos(json!([
            {"id": "1", "content": "a", "status": "completed"},
            {"id": "2", "content": "b", "status": "in_progress"},
        ])),
        todos(json!([{"id": "2", "content": "b", "status": "in_progress"}])),
        says("done"),
        says("done, and item 2 is still open"),
    ])
    .await;
    assert!(results[1].0, "{results:?}");
}
