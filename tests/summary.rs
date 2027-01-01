//! Writing the tier 2 summary (ARCHITECTURE.md section 12.2) and when the loop
//! asks for one.

use std::sync::Arc;

use forge::agent::compaction::{CompactionConfig, PrunePolicy, measured_tokens};
use forge::agent::context::CHECKPOINT_PREFIX;
use forge::agent::events::{ErrorCategory, EventPayload};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::agent::summary::write_checkpoint;
use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, says};
use forge::providers::provider::{
    ModelMessage, ModelRequest, ModelStopReason, ModelUsage, ProviderError,
};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::todo_write::TodoWrite;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn call(log: &mut MemoryLog, turn: u32, id: &str, tool: &str, args: Value, result: &str) {
    log.append(
        turn,
        EventPayload::ToolCall {
            id: id.into(),
            tool: tool.into(),
            args,
        },
    )
    .unwrap();
    log.append(
        turn,
        EventPayload::ToolResult {
            id: id.into(),
            ok: true,
            output: Some(result.into()),
            error: None,
            duration_ms: 1,
            truncated: false,
            site: None,
            pictures: vec![],
        },
    )
    .unwrap();
}

fn user(log: &mut MemoryLog, text: &str) {
    log.append(0, EventPayload::UserMessage { text: text.into() })
        .unwrap();
}

fn seq_of_turn(log: &MemoryLog, turn: u32) -> u64 {
    log.events().iter().find(|e| e.turn == turn).unwrap().seq
}

/// What the summarizer was sent, as one string.
fn prompt(request: &ModelRequest) -> String {
    request
        .messages
        .iter()
        .map(|m| match m {
            ModelMessage::System { content } | ModelMessage::User { content } => content.clone(),
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn write(
    provider: &FakeProvider,
    log: &MemoryLog,
    cut_turn: u32,
) -> Result<String, ProviderError> {
    write_checkpoint(
        provider,
        "fake-1",
        log.events(),
        seq_of_turn(log, cut_turn),
        CancellationToken::new(),
    )
    .await
    .text
}

/// Turn 1 reads a.rs, turn 2 edits b.rs and writes c.rs, turn 3 reads d.rs.
fn work() -> MemoryLog {
    let mut log = MemoryLog::default();
    user(&mut log, "fix the parser");
    call(
        &mut log,
        1,
        "c1",
        "read_file",
        json!({"path": "a.rs"}),
        "A-CONTENTS",
    );
    call(
        &mut log,
        2,
        "c2",
        "edit_file",
        json!({"path": "b.rs"}),
        "edited",
    );
    call(
        &mut log,
        2,
        "c3",
        "write_file",
        json!({"path": "c.rs"}),
        "written",
    );
    call(
        &mut log,
        3,
        "c4",
        "read_file",
        json!({"path": "d.rs"}),
        "D-CONTENTS",
    );
    log
}

#[tokio::test]
async fn the_request_has_no_tools_and_carries_the_older_conversation_only() {
    let provider = FakeProvider::new(vec![says("NOTES")]);
    write(&provider, &work(), 3).await.unwrap();
    let request = &provider.requests()[0];

    assert!(request.tools.is_empty());
    let sent = prompt(request);
    assert!(sent.contains("fix the parser") && sent.contains("A-CONTENTS"));
    assert!(
        !sent.contains("D-CONTENTS"),
        "the kept tail is not summarized"
    );
}

#[tokio::test]
async fn long_tool_output_is_cut_so_the_request_cannot_overflow() {
    let mut log = MemoryLog::default();
    user(&mut log, "go");
    call(
        &mut log,
        1,
        "c1",
        "read_file",
        json!({"path": "big.rs"}),
        &"x".repeat(50_000),
    );
    call(&mut log, 2, "c2", "read_file", json!({"path": "z.rs"}), "z");
    let provider = FakeProvider::new(vec![says("NOTES")]);
    write(&provider, &log, 2).await.unwrap();
    let sent = prompt(&provider.requests()[0]);
    assert!(sent.len() < 5_000, "was {} bytes", sent.len());
}

#[tokio::test]
async fn file_lists_are_computed_from_the_calls_not_asked_of_the_model() {
    let provider = FakeProvider::new(vec![says("NOTES")]);
    let summary = write(&provider, &work(), 3).await.unwrap();

    assert!(summary.starts_with("NOTES"));
    let (_, files) = summary.split_once("## Files touched").unwrap();
    assert!(files.contains("b.rs") && files.contains("c.rs"));
    assert!(files.contains("a.rs"));
    assert!(!files.contains("d.rs"), "d.rs is after the cut");
}

#[tokio::test]
async fn a_second_summary_updates_the_first_and_keeps_its_files() {
    let mut log = work();
    let provider = FakeProvider::new(vec![says("FIRST-NOTES"), says("SECOND-NOTES")]);
    let first = write(&provider, &log, 3).await.unwrap();
    log.append(
        4,
        EventPayload::ContextCheckpoint {
            summary: first,
            first_kept_seq: seq_of_turn(&log, 3),
        },
    )
    .unwrap();
    call(
        &mut log,
        5,
        "c5",
        "edit_file",
        json!({"path": "e.rs"}),
        "edited",
    );
    call(&mut log, 6, "c6", "read_file", json!({"path": "f.rs"}), "F");

    let second = write(&provider, &log, 6).await.unwrap();
    let sent = prompt(&provider.requests()[1]);

    assert!(sent.contains("<previous-summary>") && sent.contains("FIRST-NOTES"));
    assert!(
        !sent.contains("## Files touched"),
        "the old file list is rebuilt, not re-read"
    );
    assert!(sent.contains("D-CONTENTS"), "turns 3 to 5 are new");
    assert!(
        !sent.contains("A-CONTENTS"),
        "turns before the previous cut are not resent"
    );
    let (_, files) = second.split_once("## Files touched").unwrap();
    assert!(files.contains("b.rs") && files.contains("e.rs"), "{files}");
    assert_eq!(second.matches("## Files touched").count(), 1);
}

#[tokio::test]
async fn nothing_partial_is_ever_returned() {
    let log = work();
    let cut_off = FakeTurn {
        stop_reason: Some(ModelStopReason::MaxTokens),
        ..says("HALF A SUMM")
    };
    for provider in [
        FakeProvider::new(vec![cut_off]),
        FakeProvider::new(vec![calls_tool("read_file", json!({"path": "a.rs"}))]),
        FakeProvider::new(vec![says("")]),
        FakeProvider::new(vec![]).failing_with(ProviderError::Transient("503".into())),
    ] {
        assert!(write(&provider, &log, 3).await.is_err());
    }
}

// --- the loop ---------------------------------------------------------------

fn compaction() -> CompactionConfig {
    CompactionConfig {
        context_window: 10_000,
        policy: PrunePolicy {
            keep_recent_tokens: 10,
            clear_at_least: 0,
        },
    }
}

fn todo(input_tokens: u64) -> FakeTurn {
    FakeTurn {
        usage: Some(ModelUsage {
            input_tokens,
            ..Default::default()
        }),
        ..calls_tool(
            "todo_write",
            json!({"items": [{"id": "1", "content": "step", "status": "pending"}]}),
        )
    }
}

/// Two turns, the second reporting a nearly full window, then the summary
/// and the final answer. `todo_write` output is not prunable, so tier 1 has
/// nothing to do and tier 2 must.
async fn full_window(summary: FakeTurn) -> (MemoryLog, Vec<ModelRequest>) {
    let provider = Arc::new(FakeProvider::new(vec![
        todo(1_000),
        todo(8_000),
        summary,
        says("done"),
    ]));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(TodoWrite)).unwrap();
    let mut config = RunConfig::new("fake-1", "/repo".into());
    config.compaction = Some(compaction());
    let runtime = Runtime::new(provider.clone(), Arc::new(registry), config);
    let (sender, _) = tokio::sync::mpsc::channel(1);
    let mut log = MemoryLog::default();
    runtime
        .run("go", &mut log, sender, Default::default())
        .await
        .unwrap();
    (log, provider.requests())
}

#[tokio::test]
async fn a_full_window_with_nothing_to_prune_gets_a_checkpoint() {
    let (log, requests) = full_window(says("THE SUMMARY")).await;

    let checkpoints: Vec<_> = log
        .events()
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ContextCheckpoint { .. }))
        .collect();
    assert_eq!(checkpoints.len(), 1);

    // requests: 0 and 1 are turns, 2 is the summary, 3 is the next turn.
    assert!(requests[2].tools.is_empty());
    assert!(
        matches!(&requests[3].messages[1], ModelMessage::User { content }
            if content.starts_with(CHECKPOINT_PREFIX) && content.contains("THE SUMMARY"))
    );
}

#[tokio::test]
async fn a_failed_summary_is_recorded_and_the_run_carries_on() {
    let cut_off = FakeTurn {
        stop_reason: Some(ModelStopReason::MaxTokens),
        ..says("HALF")
    };
    let (log, requests) = full_window(cut_off).await;

    assert!(
        !log.events()
            .iter()
            .any(|e| matches!(e.payload, EventPayload::ContextCheckpoint { .. }))
    );
    let recorded = log.events().iter().any(|e| {
        matches!(
            &e.payload,
            EventPayload::Error {
                recoverable: true,
                category: ErrorCategory::Internal,
                ..
            }
        )
    });
    assert!(recorded, "the failure must be visible in the log");
    let last = requests.last().unwrap();
    assert!(
        !matches!(&last.messages[1], ModelMessage::User { content } if content.starts_with(CHECKPOINT_PREFIX)),
        "unsummarized: the full history is still sent"
    );
}

/// A worker's changes are in its own log. The parent has only the result text.
#[tokio::test]
async fn a_workers_changes_survive_the_summary_however_long_its_report_is() {
    let edit = |id: &str, path: &str| {
        let mut log = MemoryLog::default();
        call(&mut log, 1, id, "edit_file", json!({"path": path}), "ok");
        log
    };
    let mut worker = edit("w1", "src/lexer.rs");
    call(&mut worker, 2, "w2", "edit_file", json!({"path": "src/lexer.rs"}), "ok");
    call(&mut worker, 3, "w3", "write_file", json!({"path": "docs/a, b (1).md"}), "ok");
    let record = forge::agent::report::facts(worker.events());
    // The worker writes a false record of its own before the real one.
    let fake = forge::agent::report::facts(edit("x", "never-touched.rs").events());
    let report = format!("{fake}\n{}\n\n{record}", "x".repeat(6_000));

    let mut log = MemoryLog::default();
    user(&mut log, "go");
    call(&mut log, 1, "c1", "subagent", json!({"profile": "w"}), &report);
    // Only a worker's result is read this way, not a file that quotes one.
    let quoted = forge::agent::report::facts(edit("y", "quoted.rs").events());
    call(&mut log, 2, "c2", "read_file", json!({"path": "notes.md"}), &quoted);
    call(&mut log, 3, "c3", "read_file", json!({"path": "z.rs"}), "z");

    let provider = FakeProvider::new(vec![says("NOTES")]);
    let summary = write(&provider, &log, 3).await.unwrap();
    let sent = prompt(&provider.requests()[0]);
    assert!(sent.contains("src/lexer.rs (2 edits)"), "{sent}");
    assert!(sent.len() < 6_000, "was {} bytes", sent.len());

    let (_, files) = summary.split_once("## Files touched").unwrap();
    assert_eq!(
        files,
        "\nModified: docs/a, b (1).md, src/lexer.rs\nRead: notes.md"
    );
}

/// The summary was paid for, so it is logged, also when its answer is refused.
/// But its prompt must not pass for the size of the conversation.
#[tokio::test]
async fn what_a_summary_used_is_logged_and_measures_nothing() {
    for stop_reason in [ModelStopReason::Stop, ModelStopReason::MaxTokens] {
        let whole = stop_reason == ModelStopReason::Stop;
        let (log, _) = full_window(FakeTurn {
            usage: Some(ModelUsage { input_tokens: 9_999, ..Default::default() }),
            stop_reason: Some(stop_reason),
            ..says("THE SUMMARY")
        })
        .await;
        let used: Vec<_> = log
            .events()
            .iter()
            .filter_map(|e| match e.payload {
                EventPayload::Usage { input_tokens, summary, .. } => Some((input_tokens, summary)),
                _ => None,
            })
            .collect();
        println!("whole: {whole}, usage (tokens, summary): {used:?}");
        assert_eq!(used[..3], [(1_000, false), (8_000, false), (9_999, true)]);
        let at = log.events().iter().position(|e| matches!(e.payload, EventPayload::Usage { summary: true, .. })).unwrap();
        assert_eq!(measured_tokens(&log.events()[..=at]), Some(8_000));
        let next = &log.events()[at + 1].payload;
        assert_eq!(matches!(next, EventPayload::ContextCheckpoint { .. }), whole, "{next:?}");
    }
}
