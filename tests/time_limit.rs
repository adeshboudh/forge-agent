//! A run that is killed from outside leaves no `run.end` and no `run.open`
//! (SWE-bench: matplotlib-18869 and sphinx-7686, both at 20 minutes). The
//! wall-clock budget makes forge stop itself and say what was open.

use std::sync::Arc;
use std::time::{Duration, Instant};

use forge::agent::events::{EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::todo_write::TodoWrite;
use forge::tools::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize, JsonSchema)]
struct NoArgs {}

/// Stands for a test run that never ends. It would take ten minutes.
struct Slow;

impl TypedTool for Slow {
    type Args = NoArgs;
    fn name(&self) -> &'static str {
        "slow"
    }
    fn description(&self) -> &'static str {
        "never finishes in time"
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    async fn run(&self, _: NoArgs, _: ToolContext) -> ToolOutcome {
        tokio::time::sleep(Duration::from_secs(600)).await;
        ToolOutcome::success("late")
    }
}

#[tokio::test]
async fn the_clock_stops_a_run_inside_a_tool_and_the_log_says_what_was_open() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool(
            "todo_write",
            json!({"items": [{"id": "1", "content": "fix it", "status": "in_progress"}]}),
        ),
        calls_tool("slow", json!({})),
    ]));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(TodoWrite)).unwrap();
    registry.register(Arc::new(Slow)).unwrap();
    let mut config = RunConfig::new("fake-1", dir.path().to_owned());
    config.time_limit = Some(Duration::from_millis(300));
    let runtime = Runtime::new(provider, Arc::new(registry), config);
    let mut log = MemoryLog::default();
    let (render, _) = tokio::sync::mpsc::channel(1);
    let outer = CancellationToken::new();

    let began = Instant::now();
    let reason = runtime
        .run("go", &mut log, render, outer.clone())
        .await
        .unwrap();
    assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
    assert_eq!(reason, StopReason::TimeLimit);
    // The caller's own token is not cancelled by the run's timer.
    assert!(!outer.is_cancelled());

    // The tail of the log: the interrupted call, then open work, then the end.
    let tail: Vec<String> = log
        .events()
        .iter()
        .rev()
        .take(3)
        .rev()
        .map(|e| match &e.payload {
            EventPayload::ToolResult { ok, error, .. } => format!("tool.result ok={ok} {error:?}"),
            EventPayload::RunOpen { facts } => format!("run.open {facts:?}"),
            EventPayload::RunEnd { reason } => format!("run.end {reason:?}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert!(tail[0].starts_with("tool.result ok=false"), "{tail:#?}");
    assert!(tail[1].starts_with("run.open") && tail[1].contains("1 item(s)"), "{tail:#?}");
    assert_eq!(tail[2], "run.end TimeLimit", "{tail:#?}");
}

#[tokio::test]
async fn a_cancel_from_the_person_is_still_a_cancel_even_with_a_clock_running() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![calls_tool("slow", json!({}))]));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(Slow)).unwrap();
    let mut config = RunConfig::new("fake-1", dir.path().to_owned());
    config.time_limit = Some(Duration::from_secs(600));
    let runtime = Runtime::new(provider, Arc::new(registry), config);
    let mut log = MemoryLog::default();
    let (render, _) = tokio::sync::mpsc::channel(1);
    let outer = CancellationToken::new();
    let c = outer.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        c.cancel();
    });
    let reason = runtime.run("go", &mut log, render, outer).await.unwrap();
    assert_eq!(reason, StopReason::Cancelled);
}

#[test]
fn the_model_is_told_when_a_fifth_of_its_time_is_left_and_not_before() {
    use forge::agent::reminders::{Budget, reminder};
    use forge::security::permissions::PermissionMode;
    let note = |left: u64| {
        let budget = Budget {
            tasks: Vec::new(),
            turns_left: 50,
            turns_total: 100,
            time: Some((Duration::from_secs(left), Duration::from_secs(1200))),
            wrap_up: false,
            calls_left: 100,
            unfinished: None,
            leaving: None,
        };
        reminder(&[], PermissionMode::Work, &budget)
    };
    assert!(note(241).is_none());
    let text = note(240).expect("a fifth left");
    assert!(text.contains("About 4 minute(s)"), "{text}");
}
