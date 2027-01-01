//! When compaction tier 1 runs (ARCHITECTURE.md section 12.2).

use std::sync::Arc;

use forge::agent::compaction::{CompactionConfig, PrunePolicy, prune_if_over};
use forge::agent::context::PRUNED_STUB;
use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, says};
use forge::providers::provider::{ModelMessage, ModelRequest, ModelUsage};
use forge::session::{EventLog, MemoryLog};
use forge::tools::read_file::ReadFile;
use forge::tools::registry::ToolRegistry;
use serde_json::json;

const WINDOW: u64 = 10_000;

fn config() -> CompactionConfig {
    CompactionConfig {
        context_window: WINDOW,
        policy: PrunePolicy {
            keep_recent_tokens: 100,
            clear_at_least: 0,
        },
    }
}

/// Read `path`, and report `input_tokens` as the size of the request.
fn read(path: &str, input_tokens: u64) -> FakeTurn {
    FakeTurn {
        usage: Some(ModelUsage {
            input_tokens,
            ..Default::default()
        }),
        ..calls_tool("read_file", json!({ "path": path }))
    }
}

/// Run a script over three 1000-token files and return what the model was sent.
async fn run(
    compaction: Option<CompactionConfig>,
    script: Vec<FakeTurn>,
    log: &mut MemoryLog,
) -> Vec<ModelRequest> {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.path().join(name), format!("{name}\n").repeat(800)).unwrap();
    }
    let provider = Arc::new(FakeProvider::new(script));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(ReadFile)).unwrap();
    let mut run_config = RunConfig::new("fake-1", dir.path().to_path_buf());
    run_config.compaction = compaction;
    let runtime = Runtime::new(provider.clone(), Arc::new(registry), run_config);
    let (sender, _) = tokio::sync::mpsc::channel(1);
    runtime
        .run("go", log, sender, Default::default())
        .await
        .unwrap();
    provider.requests()
}

fn stubs(request: &ModelRequest) -> usize {
    request
        .messages
        .iter()
        .filter(|m| matches!(m, ModelMessage::Tool { content, .. } if content == PRUNED_STUB))
        .count()
}

fn prunes(log: &MemoryLog) -> Vec<Vec<String>> {
    log.events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ContextPruned { ids } => Some(ids.clone()),
            _ => None,
        })
        .collect()
}

/// Window use reaches exactly 75% on the third reply.
fn filling_up() -> Vec<FakeTurn> {
    vec![
        read("a.txt", 1_000),
        read("b.txt", 2_000),
        read("c.txt", 7_500),
        says("done"),
    ]
}

#[tokio::test]
async fn crossing_the_threshold_prunes_old_results_before_the_next_request() {
    let mut log = MemoryLog::default();
    let requests = run(Some(config()), filling_up(), &mut log).await;

    assert_eq!(prunes(&log).len(), 1);
    assert_eq!(prunes(&log)[0].len(), 2, "a and b, not the newest turn's c");
    assert_eq!(
        stubs(&requests[2]),
        0,
        "nothing pruned while there was room"
    );
    assert_eq!(stubs(&requests[3]), 2);
}

#[tokio::test]
async fn the_prune_event_comes_before_the_request_that_uses_it() {
    let mut log = MemoryLog::default();
    run(Some(config()), filling_up(), &mut log).await;
    let kinds: Vec<_> = log.events().iter().map(|e| &e.payload).collect();
    let pruned = kinds
        .iter()
        .position(|p| matches!(p, EventPayload::ContextPruned { .. }))
        .unwrap();
    let last_assistant = kinds
        .iter()
        .rposition(|p| matches!(p, EventPayload::AssistantMessage { .. }))
        .unwrap();
    assert!(pruned < last_assistant);
}

#[tokio::test]
async fn without_a_configured_window_nothing_is_pruned() {
    let mut log = MemoryLog::default();
    let requests = run(None, filling_up(), &mut log).await;
    assert!(prunes(&log).is_empty());
    assert_eq!(stubs(&requests[3]), 0);
}

#[tokio::test]
async fn below_the_threshold_nothing_is_pruned() {
    let mut log = MemoryLog::default();
    let script = vec![
        read("a.txt", 1_000),
        read("b.txt", 2_000),
        read("c.txt", 7_499),
        says("done"),
    ];
    run(Some(config()), script, &mut log).await;
    assert!(prunes(&log).is_empty());
}

#[test]
fn compaction_starts_at_75_percent_of_a_short_window_and_40_percent_of_1m() {
    for (window, expected) in [
        (32_000, 24_000),
        (128_000, 96_000),
        (200_000, 150_000),
        (400_000, 300_000),
        (1_000_000, 400_000),
        (2_000_000, 400_000),
    ] {
        assert_eq!(CompactionConfig::new(window).threshold(), expected);
    }
}

/// A tail as large as the threshold would leave the prompt full right after a
/// compaction, so every few turns would pay for another summary.
#[test]
fn the_kept_tail_never_takes_more_than_half_the_threshold() {
    for window in [8_000, 32_000, 64_000, 128_000, 1_000_000] {
        let config = CompactionConfig::new(window);
        let tail = config.policy.keep_recent_tokens as u64;
        assert!(tail <= config.threshold() / 2, "{window}: tail {tail}");
    }
    let large = CompactionConfig::new(128_000);
    assert_eq!(large.policy.keep_recent_tokens, 20_000);
}

#[test]
fn a_usage_reading_from_before_a_prune_is_not_trusted() {
    let mut log = MemoryLog::default();
    let usage = |input_tokens| EventPayload::Usage {
        input_tokens,
        output_tokens: 1,
        cache_read_tokens: None,
        cost_usd: None,
        summary: false,
    };
    let result = |id: &str| EventPayload::ToolResult {
        id: id.into(),
        ok: true,
        output: Some("x".repeat(4000)),
        error: None,
        duration_ms: 1,
        truncated: false,
        site: None,
        pictures: vec![],
    };
    let call = |id: &str| EventPayload::ToolCall {
        id: id.into(),
        tool: "read_file".into(),
        args: json!({}),
    };
    for (turn, id) in [(1, "r1"), (2, "r2"), (3, "r3")] {
        log.append(turn, usage(9_000)).unwrap();
        log.append(turn, call(id)).unwrap();
        log.append(turn, result(id)).unwrap();
    }
    log.append(3, usage(9_000)).unwrap();
    assert!(!prune_if_over(log.events(), &config()).is_empty());

    log.append(
        4,
        EventPayload::ContextPruned {
            ids: vec!["r1".into()],
        },
    )
    .unwrap();
    assert!(
        prune_if_over(log.events(), &config()).is_empty(),
        "the 9000 describes a prompt that no longer exists"
    );
}
