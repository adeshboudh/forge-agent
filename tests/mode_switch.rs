//! Changing the permission mode while a run goes on (Shift+Tab in the TUI):
//! the request arrives on the control socket, the loop reads it before its
//! next check, and the log says which mode each call was judged under.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use forge::agent::events::{ApprovalChoice, EventPayload};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::security::permissions::{
    ApprovalFuture, ApprovalRequest, Approver, LiveMode, PermissionMode,
};
use forge::session::control::{Request, send, serve};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize, JsonSchema)]
struct NoArgs {}

struct Write(Arc<AtomicUsize>);

impl TypedTool for Write {
    type Args = NoArgs;
    fn name(&self) -> &'static str {
        "write"
    }
    fn description(&self) -> &'static str {
        "Writes."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::WorkspaceWrite
    }
    async fn run(&self, _: NoArgs, _: ToolContext) -> ToolOutcome {
        self.0.fetch_add(1, Ordering::SeqCst);
        ToolOutcome::success("written")
    }
}

/// A read-only tool that asks for a mode, standing in for a person pressing
/// the key while the model works.
struct Flip(LiveMode, PermissionMode);

impl TypedTool for Flip {
    type Args = NoArgs;
    fn name(&self) -> &'static str {
        "flip"
    }
    fn description(&self) -> &'static str {
        "Looks."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    async fn run(&self, _: NoArgs, _: ToolContext) -> ToolOutcome {
        self.0.set(self.1);
        ToolOutcome::success("looked")
    }
}

struct AllowAll;

impl Approver for AllowAll {
    fn ask(&self, _: ApprovalRequest) -> ApprovalFuture<'_> {
        Box::pin(async { ApprovalChoice::Allow })
    }
}

/// Starts in `start`, asks for `then` after the first call, then tries a write.
async fn run(start: PermissionMode, then: PermissionMode) -> (MemoryLog, usize) {
    let ran = Arc::new(AtomicUsize::new(0));
    let live = LiveMode::default();
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(Write(ran.clone()))).unwrap();
    registry
        .register(Arc::new(Flip(live.clone(), then)))
        .unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("flip", json!({})),
        calls_tool("write", json!({})),
        says("done"),
    ]));
    let mut config = RunConfig::new("fake-1", "/repo".into());
    config.mode = start;
    let runtime = Runtime::new(provider, Arc::new(registry), config)
        .with_approver(Arc::new(AllowAll))
        .with_live_mode(live);
    let mut log = MemoryLog::default();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    runtime
        .run("go", &mut log, sender, CancellationToken::new())
        .await
        .unwrap();
    let count = ran.load(Ordering::SeqCst);
    (log, count)
}

fn changes(log: &MemoryLog) -> Vec<(String, String)> {
    log.events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ModeChange { from, to } => Some((from.clone(), to.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn the_ring_is_plan_work_auto_and_bypass_is_not_in_it() {
    use PermissionMode::{Auto, Bypass, Plan, Work};
    assert_eq!(Plan.next(), Work);
    assert_eq!(Work.next(), Auto);
    assert_eq!(Auto.next(), Plan);
    assert_eq!(Bypass.next(), Bypass);
    assert_eq!(PermissionMode::from_label("auto"), Some(Auto));
    for old in ["full", "sandbox"] {
        assert_eq!(PermissionMode::from_label(old), None, "not read as a mode of today");
    }
    assert_eq!(PermissionMode::from_label("nope"), None);
}

#[tokio::test]
async fn a_switch_to_plan_mid_run_refuses_the_next_write_and_the_log_says_why() {
    let (log, ran) = run(PermissionMode::Work, PermissionMode::Plan).await;
    assert_eq!(ran, 0, "the write must not run in plan mode");
    assert_eq!(changes(&log), [("work".to_owned(), "plan".to_owned())]);
    // The change is in the log before the write was judged.
    let events = log.events();
    let change = events
        .iter()
        .position(|e| matches!(e.payload, EventPayload::ModeChange { .. }))
        .unwrap();
    let write = events
        .iter()
        .position(|e| matches!(&e.payload, EventPayload::ToolCall { tool, .. } if tool == "write"))
        .unwrap();
    assert!(
        change < write,
        "mode.change comes before the call it governs: {change} {write}"
    );
    let refused = events.iter().any(|e| {
        matches!(&e.payload, EventPayload::ToolResult { error: Some(m), .. } if m.contains("plan mode"))
    });
    assert!(refused, "{events:#?}");
}

#[tokio::test]
async fn a_switch_to_auto_mid_run_lets_the_next_write_through() {
    let (log, ran) = run(PermissionMode::Plan, PermissionMode::Auto).await;
    assert_eq!(ran, 1);
    assert_eq!(changes(&log), [("plan".to_owned(), "auto".to_owned())]);
}

#[tokio::test]
async fn no_request_means_no_change_event() {
    let (log, _) = run(PermissionMode::Work, PermissionMode::Work).await;
    assert!(changes(&log).is_empty());
}

#[tokio::test]
async fn the_socket_sets_the_mode_but_never_to_bypass_or_a_stranger() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    let live = server.live_mode();
    assert_eq!(live.get(), None);
    let set = |mode: &str| Request::SetMode { mode: mode.into() };
    for refused in ["bypass", "sandbox", "full", "root", ""] {
        send(dir.path(), "s1", &set(refused)).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(live.get(), None, "none of those is a mode a key may pick");
    send(dir.path(), "s1", &set("auto")).await.unwrap();
    for _ in 0..50 {
        if live.get().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(live.get(), Some(PermissionMode::Auto));
}
