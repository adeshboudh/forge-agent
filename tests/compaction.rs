//! Tier 1 compaction (ARCHITECTURE.md section 12.2): a recorded `context.pruned`
//! event changes what the builder sends and nothing else.

use forge::agent::context::{PRUNED_STUB, build_messages};
use forge::agent::events::EventPayload;
use forge::providers::provider::ModelMessage;
use forge::session::{EventLog, MemoryLog};
use serde_json::json;

/// One user message, then one `read_file` call and its result per id.
fn log_with_reads(ids: &[&str]) -> MemoryLog {
    let mut log = MemoryLog::default();
    log.append(0, EventPayload::UserMessage { text: "go".into() })
        .unwrap();
    for (turn, id) in (1..).zip(ids) {
        log.append(
            turn,
            EventPayload::ToolCall {
                id: (*id).into(),
                tool: "read_file".into(),
                args: json!({"path": format!("{id}.rs")}),
            },
        )
        .unwrap();
        log.append(
            turn,
            EventPayload::ToolResult {
                id: (*id).into(),
                ok: true,
                output: Some(format!("contents of {id}")),
                error: None,
                duration_ms: 1,
                truncated: false,
                site: None,
                pictures: vec![],
            },
        )
        .unwrap();
    }
    log
}

fn prune(log: &mut MemoryLog, ids: &[&str]) {
    let ids = ids.iter().map(|id| (*id).to_owned()).collect();
    log.append(9, EventPayload::ContextPruned { ids }).unwrap();
}

/// Contents of the tool messages, in order.
fn tool_contents(log: &MemoryLog) -> Vec<String> {
    build_messages(log.events())
        .into_iter()
        .filter_map(|m| match m {
            ModelMessage::Tool { content, .. } => Some(content),
            _ => None,
        })
        .collect()
}

#[test]
fn without_a_prune_event_nothing_changes() {
    let log = log_with_reads(&["a", "b"]);
    assert_eq!(tool_contents(&log), ["contents of a", "contents of b"]);
}

#[test]
fn a_pruned_result_becomes_a_stub_and_the_rest_stay() {
    let mut log = log_with_reads(&["a", "b"]);
    prune(&mut log, &["a"]);
    assert_eq!(tool_contents(&log), [PRUNED_STUB, "contents of b"]);
}

#[test]
fn the_call_survives_so_the_model_still_sees_what_was_done() {
    let mut log = log_with_reads(&["a"]);
    let before = build_messages(log.events());
    prune(&mut log, &["a"]);
    let after = build_messages(log.events());

    assert_eq!(before.len(), after.len(), "pruning must not drop a message");
    let calls = |messages: &[ModelMessage]| -> Vec<_> {
        messages
            .iter()
            .filter_map(|m| match m {
                ModelMessage::Assistant { tool_calls, .. } => Some(tool_calls.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(calls(&before), calls(&after));
}

#[test]
fn prune_events_add_up() {
    let mut log = log_with_reads(&["a", "b", "c"]);
    prune(&mut log, &["a"]);
    prune(&mut log, &["b"]);
    assert_eq!(
        tool_contents(&log),
        [PRUNED_STUB, PRUNED_STUB, "contents of c"]
    );
}

#[test]
fn the_prune_event_survives_a_restart() {
    let event = EventPayload::ContextPruned {
        ids: vec!["a".into()],
    };
    assert!(event.is_durable());
}
