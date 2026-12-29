use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use forge::agent::events::{ApprovalChoice, EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::security::permissions::{
    ApprovalFuture, ApprovalRequest, Approver, PermissionDecision, PermissionMode, decide,
};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[test]
fn the_decision_table() {
    use PermissionMode::{Auto, Bypass, Plan, Work};
    use ToolRisk::{Destructive, ExternalEffect, ReadOnly, RemoteEffect, WorkspaceWrite};
    let kind = |mode, risk| match decide(mode, risk) {
        PermissionDecision::Allow => "allow",
        PermissionDecision::Ask { .. } => "ask",
        PermissionDecision::Deny { .. } => "deny",
    };
    let table = [
        (ReadOnly, ["allow", "allow", "allow", "allow"]),
        (WorkspaceWrite, ["deny", "ask", "allow", "allow"]),
        (ExternalEffect, ["deny", "ask", "allow", "allow"]),
        (RemoteEffect, ["deny", "ask", "ask", "allow"]),
        (Destructive, ["deny", "ask", "ask", "allow"]),
    ];
    for (risk, expected) in table {
        for (mode, want) in [Plan, Work, Auto, Bypass].into_iter().zip(expected) {
            assert_eq!(kind(mode, risk), want, "{mode:?} {risk:?}");
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct NoArgs {}

#[derive(Default)]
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

/// Answers with a fixed choice, or never, and remembers what it was asked.
struct Scripted {
    answer: Option<ApprovalChoice>,
    asked: Mutex<Vec<ApprovalRequest>>,
    cancel: Option<CancellationToken>,
}

impl Approver for Scripted {
    fn ask(&self, request: ApprovalRequest) -> ApprovalFuture<'_> {
        self.asked.lock().unwrap().push(request);
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        match self.answer {
            Some(choice) => Box::pin(async move { choice }),
            None => Box::pin(std::future::pending()),
        }
    }
}

struct Run {
    reason: StopReason,
    log: MemoryLog,
    ran: usize,
    asked: usize,
}

async fn run(mode: PermissionMode, answer: Option<ApprovalChoice>) -> Run {
    let ran = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(Write(ran.clone()))).unwrap();
    let cancel = CancellationToken::new();
    let approver = Arc::new(Scripted {
        answer,
        asked: Mutex::default(),
        cancel: answer.is_none().then(|| cancel.clone()),
    });
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("write", json!({})),
        says("done"),
    ]));
    let mut config = RunConfig::new("fake-1", "/repo".into());
    config.mode = mode;
    let runtime =
        Runtime::new(provider, Arc::new(registry), config).with_approver(approver.clone());
    let mut log = MemoryLog::default();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    let reason = runtime.run("go", &mut log, sender, cancel).await.unwrap();
    let asked = approver.asked.lock().unwrap().len();
    Run {
        reason,
        log,
        ran: ran.load(Ordering::SeqCst),
        asked,
    }
}

fn types(log: &MemoryLog) -> Vec<String> {
    log.events()
        .iter()
        .map(|e| {
            serde_json::to_value(e).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

fn result_text(log: &MemoryLog) -> String {
    log.events()
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::ToolResult { output, error, .. } => output.clone().or(error.clone()),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn an_allowed_request_runs_and_is_recorded_first() {
    let run = run(PermissionMode::Work, Some(ApprovalChoice::Allow)).await;
    assert_eq!((run.ran, run.asked), (1, 1));
    assert_eq!(
        types(&run.log)[2..7],
        [
            "usage",
            "tool.call",
            "approval.required",
            "approval.decision",
            "tool.result"
        ]
    );
}

#[tokio::test]
async fn a_refusal_stops_the_tool_and_the_model_is_told() {
    let run = run(PermissionMode::Work, Some(ApprovalChoice::Deny)).await;
    assert_eq!(run.ran, 0);
    assert_eq!(run.reason, StopReason::FinalResponse);
    assert!(result_text(&run.log).contains("user declined"));
}

#[tokio::test]
async fn plan_denies_and_auto_allows_without_asking() {
    let plan = run(PermissionMode::Plan, Some(ApprovalChoice::Allow)).await;
    assert_eq!((plan.ran, plan.asked), (0, 0));
    assert!(result_text(&plan.log).contains("Permission denied"));

    let auto = run(PermissionMode::Auto, Some(ApprovalChoice::Deny)).await;
    assert_eq!((auto.ran, auto.asked), (1, 0));
}

#[tokio::test]
async fn cancelling_while_waiting_runs_nothing() {
    let run = run(PermissionMode::Work, None).await;
    assert_eq!(run.ran, 0);
    assert_eq!(run.reason, StopReason::Cancelled);
    assert!(result_text(&run.log).contains("cancelled"));
}
