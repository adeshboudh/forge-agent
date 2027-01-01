//! Starting a run on a log that an earlier process left behind
//! (ARCHITECTURE.md section 12): the history must be valid for a provider.

use std::sync::Arc;

use forge::agent::events::{ApprovalChoice, EventPayload};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, says};
use forge::providers::provider::{ModelMessage, ModelRequest};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use serde_json::json;

/// What an earlier process left: a question, a tool call, and nothing more.
fn crashed_after(extra: Vec<EventPayload>) -> MemoryLog {
    let mut log = MemoryLog::default();
    let mut put = |turn, payload| {
        log.append(turn, payload).unwrap();
    };
    put(
        0,
        EventPayload::RunStart {
            input: "build it".into(),
            cwd: "/repo".into(),
            provider: "fake".into(),
            model: "fake-1".into(),
            context_window: None,
            mode: None,
            effort: None,
        },
    );
    put(
        0,
        EventPayload::UserMessage {
            text: "build it".into(),
        },
    );
    put(
        1,
        EventPayload::ToolCall {
            id: "c1".into(),
            tool: "bash".into(),
            args: json!({"command": "make"}),
        },
    );
    for payload in extra {
        put(1, payload);
    }
    log
}

fn required() -> EventPayload {
    EventPayload::ApprovalRequired {
        id: "c1".into(),
        tool: "bash".into(),
        args: json!({"command": "make"}),
        reason: "runs a command".into(),
        can_remember: false,
        covers: None,
    }
}

fn decided(decision: ApprovalChoice) -> EventPayload {
    EventPayload::ApprovalDecision {
        id: "c1".into(),
        decision,
        remembered: false,
    }
}

async fn resume(log: &mut MemoryLog) -> ModelRequest {
    let provider = Arc::new(FakeProvider::new(vec![says("ok")]));
    let runtime = Runtime::new(
        provider.clone(),
        Arc::new(ToolRegistry::default()),
        RunConfig::new("fake-1", "/repo".into()),
    );
    let (sender, _) = tokio::sync::mpsc::channel(1);
    runtime
        .run("carry on", log, sender, Default::default())
        .await
        .unwrap();
    provider.requests().remove(0)
}

fn answer_to_c1(request: &ModelRequest) -> String {
    request
        .messages
        .iter()
        .find_map(|m| match m {
            ModelMessage::Tool {
                tool_call_id,
                content,
                ok,
                ..
            } if tool_call_id == "c1" => {
                assert!(!ok, "a repaired call is a failure");
                Some(content.clone())
            }
            _ => None,
        })
        .expect("every call must be answered before the provider sees the history")
}

#[tokio::test]
async fn a_call_with_no_result_is_answered_so_the_provider_accepts_the_history() {
    let mut log = crashed_after(vec![]);
    let request = resume(&mut log).await;
    assert!(answer_to_c1(&request).contains("may have"));
}

#[tokio::test]
async fn the_answer_follows_its_call_directly() {
    let mut log = crashed_after(vec![]);
    let request = resume(&mut log).await;
    let call = request
        .messages
        .iter()
        .position(
            |m| matches!(m, ModelMessage::Assistant { tool_calls, .. } if !tool_calls.is_empty()),
        )
        .unwrap();
    assert!(matches!(
        request.messages[call + 1],
        ModelMessage::Tool { .. }
    ));
}

#[tokio::test]
async fn a_call_still_waiting_for_approval_is_known_not_to_have_run() {
    let mut log = crashed_after(vec![required()]);
    let request = resume(&mut log).await;
    let said = answer_to_c1(&request);
    assert!(
        said.contains("not run") && !said.contains("may have"),
        "{said}"
    );
}

#[tokio::test]
async fn a_denied_call_is_known_not_to_have_run() {
    let mut log = crashed_after(vec![required(), decided(ApprovalChoice::Deny)]);
    let request = resume(&mut log).await;
    assert!(answer_to_c1(&request).contains("not run"));
}

#[tokio::test]
async fn an_approved_call_may_have_run() {
    let mut log = crashed_after(vec![required(), decided(ApprovalChoice::Allow)]);
    let request = resume(&mut log).await;
    assert!(answer_to_c1(&request).contains("may have"));
}

#[tokio::test]
async fn the_repair_is_recorded_before_the_new_message() {
    let mut log = crashed_after(vec![]);
    resume(&mut log).await;
    let kinds: Vec<&str> = log
        .events()
        .iter()
        .map(|e| match e.payload {
            EventPayload::ToolResult { .. } => "result",
            EventPayload::UserMessage { .. } => "user",
            EventPayload::RunStart { .. } => "start",
            _ => "other",
        })
        .collect();
    let repaired = kinds.iter().rposition(|k| *k == "result").unwrap();
    let new_message = kinds.iter().rposition(|k| *k == "user").unwrap();
    let new_run = kinds.iter().rposition(|k| *k == "start").unwrap();
    assert!(new_run < repaired && repaired < new_message, "{kinds:?}");
}

#[tokio::test]
async fn a_call_that_was_answered_is_left_alone() {
    let mut log = crashed_after(vec![EventPayload::ToolResult {
        id: "c1".into(),
        ok: true,
        output: Some("built".into()),
        error: None,
        duration_ms: 5,
        truncated: false,
        site: None,
        pictures: vec![],
    }]);
    resume(&mut log).await;
    let results = log
        .events()
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ToolResult { .. }))
        .count();
    assert_eq!(results, 1);
}

#[tokio::test]
async fn resuming_twice_repairs_once() {
    let mut log = crashed_after(vec![]);
    resume(&mut log).await;
    resume(&mut log).await;
    let results = log
        .events()
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ToolResult { .. }))
        .count();
    assert_eq!(results, 1);
}
