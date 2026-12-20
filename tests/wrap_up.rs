//! A run that works until the cap never gives the finish gate a turn to act
//! (SWE-bench: 5 of the 6 runs that ended with open work were on turn 100).
//! Forge now withholds tools on one turn near the end, so the model must
//! report, and the gate can still send it back to work.

use std::sync::Arc;

use forge::agent::events::{EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::todo_write::TodoWrite;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn a_run_that_keeps_working_is_made_to_report_and_then_sent_back_once() {
    let item = json!({"items": [{"id": "1", "content": "fix it", "status": "in_progress"}]});
    let mut script = Vec::new();
    // Turns 1 to 37: work, with an item open all along.
    for _ in 0..37 {
        script.push(calls_tool("todo_write", item.clone()));
    }
    script.push(says("status: nothing finished")); // turn 38, no tools offered
    script.push(calls_tool("todo_write", item.clone())); // turn 39, sent back
    script.push(says("still open")); // turn 40, the last

    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(script));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(TodoWrite)).unwrap();
    let mut config = RunConfig::new("fake-1", dir.path().to_owned());
    config.max_turns = 40;
    let runtime = Runtime::new(provider.clone(), Arc::new(registry), config);
    let mut log = MemoryLog::default();
    let (render, _) = tokio::sync::mpsc::channel(1);
    let reason = runtime
        .run("go", &mut log, render, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reason, StopReason::FinalResponse);

    // The event trace: which turns got which note.
    let notes: Vec<(u32, String)> = log
        .events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ContextReminder { text } => Some((e.turn, text.clone())),
            _ => None,
        })
        .collect();
    let on = |turn: u32, needle: &str| {
        notes
            .iter()
            .any(|(t, text)| *t == turn && text.contains(needle))
    };
    assert!(on(33, "used 80% of your turns (8 left)"), "{notes:#?}");
    assert!(on(33, "Open: 1 item(s)"), "the early note names what is open");
    assert!(!on(32, "80%"), "not before the line");
    assert!(on(38, "no tools are offered"), "{notes:#?}");
    assert!(on(39, "You gave a final answer, but"), "the gate acts: {notes:#?}");

    // Tools: offered on every turn except the 38th.
    let offered: Vec<usize> = provider
        .requests()
        .iter()
        .map(|r| r.tools.len())
        .collect();
    assert_eq!(offered.len(), 40);
    for (i, n) in offered.iter().enumerate() {
        let turn = i + 1;
        assert_eq!(*n == 0, turn == 38, "turn {turn} offered {n} tools");
    }
}
