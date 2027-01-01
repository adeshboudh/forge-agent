//! Tier 2 compaction mechanism (ARCHITECTURE.md section 12.2): a recorded
//! checkpoint replaces the older part of the history with a summary.

use forge::agent::compaction::{PrunePolicy, checkpoint_cut};
use forge::agent::context::{CHECKPOINT_PREFIX, build_messages};
use forge::agent::events::EventPayload;
use forge::providers::provider::ModelMessage;
use forge::session::{EventLog, MemoryLog};
use serde_json::json;

/// A run start, instructions, a question, then `turns` read-file turns of
/// `tokens` each. Returns the log.
fn history(turns: u32, tokens: usize) -> MemoryLog {
    let mut log = MemoryLog::default();
    log.append(
        0,
        EventPayload::ProjectInstructions {
            paths: vec!["AGENTS.md".into()],
            text: "RULES-FROM-AGENTS-MD".into(),
        },
    )
    .unwrap();
    log.append(0, EventPayload::UserMessage { text: "go".into() })
        .unwrap();
    for turn in 1..=turns {
        let id = format!("c{turn}");
        log.append(
            turn,
            EventPayload::AssistantMessage {
                text: format!("thinking-{turn}"),
                is_final: false,
            },
        )
        .unwrap();
        log.append(
            turn,
            EventPayload::ToolCall {
                id: id.clone(),
                tool: "read_file".into(),
                args: json!({}),
            },
        )
        .unwrap();
        log.append(
            turn,
            EventPayload::ToolResult {
                id,
                ok: true,
                output: Some(format!("result-{turn} ").repeat(tokens / 2)),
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

fn checkpoint(log: &mut MemoryLog, summary: &str, first_kept_seq: u64) {
    log.append(
        9,
        EventPayload::ContextCheckpoint {
            summary: summary.into(),
            first_kept_seq,
        },
    )
    .unwrap();
}

/// A checkpoint that keeps everything from the start of `turn`. The seq is
/// worked out first: `checkpoint(&mut log, .., seq_of_turn(&log, ..))` would
/// borrow the log mutably and immutably in one call.
fn checkpoint_at_turn(log: &mut MemoryLog, summary: &str, turn: u32) {
    let seq = seq_of_turn(log, turn);
    checkpoint(log, summary, seq);
}

/// Seq of the first event of `turn`.
fn seq_of_turn(log: &MemoryLog, turn: u32) -> u64 {
    log.events().iter().find(|e| e.turn == turn).unwrap().seq
}

fn text(messages: &[ModelMessage]) -> String {
    format!("{messages:?}")
}

#[test]
fn a_checkpoint_replaces_older_history_with_its_summary() {
    let mut log = history(4, 100);
    checkpoint_at_turn(&mut log, "SUMMARY-OF-EARLY-WORK", 3);
    let messages = build_messages(log.events());
    let all = text(&messages);

    assert!(all.contains("SUMMARY-OF-EARLY-WORK"));
    assert!(all.contains(CHECKPOINT_PREFIX));
    assert!(!all.contains("thinking-1") && !all.contains("result-2"));
    assert!(all.contains("thinking-3") && all.contains("result-4"));
}

#[test]
fn the_summary_comes_right_after_the_system_prompt() {
    let mut log = history(3, 100);
    checkpoint_at_turn(&mut log, "S", 2);
    let messages = build_messages(log.events());
    assert!(matches!(messages[0], ModelMessage::System { .. }));
    assert!(
        matches!(&messages[1], ModelMessage::User { content } if content.starts_with(CHECKPOINT_PREFIX))
    );
}

#[test]
fn project_instructions_survive_even_though_they_precede_the_cut() {
    let mut log = history(3, 100);
    checkpoint_at_turn(&mut log, "S", 3);
    let messages = build_messages(log.events());
    assert!(
        matches!(&messages[0], ModelMessage::System { content } if content.contains("RULES-FROM-AGENTS-MD"))
    );
}

#[test]
fn a_later_checkpoint_replaces_an_earlier_one() {
    let mut log = history(4, 100);
    checkpoint_at_turn(&mut log, "FIRST", 2);
    checkpoint_at_turn(&mut log, "SECOND", 4);
    let all = text(&build_messages(log.events()));
    assert!(all.contains("SECOND") && !all.contains("FIRST"));
    assert!(!all.contains("result-3"));
}

#[test]
fn no_tool_result_is_left_without_its_call() {
    let mut log = history(4, 100);
    checkpoint_at_turn(&mut log, "S", 3);
    let messages = build_messages(log.events());
    let called: Vec<&str> = messages
        .iter()
        .flat_map(|m| match m {
            ModelMessage::Assistant { tool_calls, .. } => {
                tool_calls.iter().map(|c| c.id.as_str()).collect()
            }
            _ => Vec::new(),
        })
        .collect();
    for message in &messages {
        if let ModelMessage::Tool { tool_call_id, .. } = message {
            assert!(
                called.contains(&tool_call_id.as_str()),
                "orphan {tool_call_id}"
            );
        }
    }
}

#[test]
fn the_checkpoint_event_survives_a_restart() {
    let event = EventPayload::ContextCheckpoint {
        summary: "S".into(),
        first_kept_seq: 3,
    };
    assert!(event.is_durable());
}

fn policy(keep_recent_tokens: usize) -> PrunePolicy {
    PrunePolicy {
        keep_recent_tokens,
        clear_at_least: 0,
    }
}

#[test]
fn the_cut_falls_on_the_start_of_a_turn() {
    let log = history(6, 1000);
    let cut = checkpoint_cut(log.events(), &policy(2500)).unwrap();
    let event = &log.events()[cut as usize];
    let first_of_its_turn = log.events().iter().find(|e| e.turn == event.turn).unwrap();
    assert_eq!(
        event.seq, first_of_its_turn.seq,
        "never between a call and its result"
    );
}

#[test]
fn the_kept_tail_is_at_least_the_budget() {
    let log = history(6, 1000);
    let cut = checkpoint_cut(log.events(), &policy(2500)).unwrap();
    let kept_turns = log.events()[cut as usize..]
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ToolResult { .. }))
        .count();
    assert!(
        kept_turns >= 3,
        "2500 tokens is at least three 1000-token results"
    );
}

#[test]
fn a_short_history_has_nothing_to_summarize() {
    let log = history(2, 100);
    assert_eq!(checkpoint_cut(log.events(), &policy(50_000)), None);
}

#[test]
fn the_newest_turn_is_always_kept() {
    let log = history(3, 5000);
    let cut = checkpoint_cut(log.events(), &policy(10)).unwrap();
    assert!(cut <= seq_of_turn(&log, 3));
}

#[test]
fn a_second_cut_must_move_forward() {
    let mut log = history(6, 1000);
    let first = checkpoint_cut(log.events(), &policy(2500)).unwrap();
    checkpoint(&mut log, "S", first);
    assert_eq!(
        checkpoint_cut(log.events(), &policy(2500)),
        None,
        "nothing new beyond the kept tail to summarize"
    );
}
