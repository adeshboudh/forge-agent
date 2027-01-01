//! Which tool results tier 1 compaction removes (ARCHITECTURE.md section 12.2).

use forge::agent::compaction::{PrunePolicy, plan_picture_prune, plan_prune};
use forge::agent::events::{EventPayload, Picture};
use forge::providers::provider::ImageKind;
use forge::session::{EventLog, MemoryLog};
use serde_json::json;

/// 4 characters is about one token, so this is `tokens` tokens of output.
fn text(tokens: usize) -> String {
    "x".repeat(tokens * 4)
}

fn start() -> MemoryLog {
    let mut log = MemoryLog::default();
    log.append(0, EventPayload::UserMessage { text: "go".into() })
        .unwrap();
    log
}

/// One call and its result, in `turn`.
fn call(log: &mut MemoryLog, turn: u32, id: &str, tool: &str, ok: bool, tokens: usize) {
    log.append(
        turn,
        EventPayload::ToolCall {
            id: id.into(),
            tool: tool.into(),
            args: json!({}),
        },
    )
    .unwrap();
    let body = Some(text(tokens));
    log.append(
        turn,
        EventPayload::ToolResult {
            id: id.into(),
            ok,
            output: if ok { body.clone() } else { None },
            error: if ok { None } else { body },
            duration_ms: 1,
            truncated: false,
            site: None,
            pictures: vec![],
        },
    )
    .unwrap();
}

fn read(log: &mut MemoryLog, turn: u32, id: &str, tokens: usize) {
    call(log, turn, id, "read_file", true, tokens);
}

fn policy(keep_recent_tokens: usize) -> PrunePolicy {
    PrunePolicy {
        keep_recent_tokens,
        clear_at_least: 0,
    }
}

#[test]
fn old_results_go_and_the_recent_tail_stays() {
    let mut log = start();
    read(&mut log, 1, "r1", 1000);
    read(&mut log, 2, "r2", 1000);
    read(&mut log, 3, "r3", 1000);
    assert_eq!(plan_prune(log.events(), &policy(1500)), ["r1"]);
}

#[test]
fn a_short_history_has_nothing_to_prune() {
    let mut log = start();
    read(&mut log, 1, "r1", 1000);
    read(&mut log, 2, "r2", 1000);
    assert!(plan_prune(log.events(), &policy(50_000)).is_empty());
}

#[test]
fn the_latest_turn_is_never_pruned_even_when_it_alone_exceeds_the_budget() {
    // The model has not read these results yet.
    let mut log = start();
    read(&mut log, 1, "old", 1000);
    read(&mut log, 2, "new_a", 5000);
    read(&mut log, 2, "new_b", 5000);
    assert_eq!(plan_prune(log.events(), &policy(100)), ["old"]);
}

#[test]
fn only_rerunnable_read_tools_are_pruned() {
    let mut log = start();
    call(&mut log, 1, "g", "grep", true, 1000);
    call(&mut log, 1, "b", "bash", true, 1000);
    call(&mut log, 1, "s", "load_skill", true, 1000);
    call(&mut log, 1, "w", "write_file", true, 1000);
    read(&mut log, 2, "latest", 10);
    assert_eq!(plan_prune(log.events(), &policy(1)), ["g"]);
}

#[test]
fn failures_are_kept() {
    let mut log = start();
    call(&mut log, 1, "bad", "read_file", false, 1000);
    read(&mut log, 2, "latest", 10);
    assert!(plan_prune(log.events(), &policy(1)).is_empty());
}

#[test]
fn a_result_is_not_pruned_twice() {
    let mut log = start();
    read(&mut log, 1, "r1", 1000);
    read(&mut log, 2, "r2", 1000);
    read(&mut log, 3, "r3", 1000);
    log.append(
        3,
        EventPayload::ContextPruned {
            ids: vec!["r1".into()],
        },
    )
    .unwrap();
    assert!(plan_prune(log.events(), &policy(1500)).is_empty());
}

#[test]
fn a_prune_that_would_save_little_is_not_worth_breaking_the_cache() {
    let mut log = start();
    read(&mut log, 1, "r1", 1000);
    read(&mut log, 2, "r2", 1000);
    read(&mut log, 3, "r3", 1000);
    let worth_it = PrunePolicy {
        keep_recent_tokens: 1500,
        clear_at_least: 5000,
    };
    assert!(plan_prune(log.events(), &worth_it).is_empty());
}

/// One screenshot result with `count` pictures and almost no text.
fn shot(log: &mut MemoryLog, turn: u32, id: &str, count: usize) {
    let picture = Picture {
        file: format!("{id}.png"),
        kind: ImageKind::Png,
        bytes: 1,
    };
    log.append(
        turn,
        EventPayload::ToolResult {
            id: id.into(),
            ok: true,
            output: Some("shot".into()),
            error: None,
            duration_ms: 1,
            truncated: false,
            site: None,
            pictures: vec![picture; count],
        },
    )
    .unwrap();
}

#[test]
fn pictures_go_in_batches_and_the_newest_four_stay() {
    let mut log = start();
    let mut pruned_at = Vec::new();
    for turn in 1..=30 {
        shot(&mut log, turn, &format!("s{turn}"), 1);
        let ids = plan_picture_prune(log.events());
        if !ids.is_empty() {
            pruned_at.push((turn, ids.len(), ids[0].clone()));
            log.append(turn + 1, EventPayload::ContextPruned { ids }).unwrap();
        }
    }
    // Nine at a time, so the cache is lost once in nine screenshots.
    let expected = [(13, 9, "s1"), (22, 9, "s10")].map(|(t, n, id)| (t, n, id.to_owned()));
    assert_eq!(pruned_at, expected);
}

#[test]
fn pictures_the_model_has_not_seen_yet_are_never_dropped() {
    let mut log = start();
    shot(&mut log, 1, "old", 1);
    for id in ["a", "b", "c", "d"] {
        shot(&mut log, 2, id, 4);
    }
    assert_eq!(plan_picture_prune(log.events()), ["old"]);
}

#[test]
fn pictures_behind_a_summary_are_not_counted() {
    let mut log = start();
    for turn in 1..=12 {
        shot(&mut log, turn, &format!("s{turn}"), 1);
    }
    let checkpoint = EventPayload::ContextCheckpoint {
        summary: "earlier".into(),
        first_kept_seq: log.events()[8].seq,
    };
    log.append(13, checkpoint).unwrap();
    shot(&mut log, 13, "s13", 1);
    assert!(plan_picture_prune(log.events()).is_empty());
}

#[test]
fn a_picture_counts_toward_the_budget_though_its_text_is_short() {
    let mut log = start();
    shot(&mut log, 1, "s1", 1);
    shot(&mut log, 2, "s2", 1);
    shot(&mut log, 3, "s3", 1);
    assert_eq!(plan_prune(log.events(), &policy(2000)), ["s1"]);
}
