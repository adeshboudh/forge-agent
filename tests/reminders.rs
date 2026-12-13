use std::sync::Arc;

use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, says};
use forge::providers::provider::{ModelMessage, ModelRequest};
use forge::security::permissions::PermissionMode;
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::todo_write::TodoWrite;
use serde_json::json;

async fn run(config: RunConfig, script: Vec<FakeTurn>, log: &mut MemoryLog) -> Vec<ModelRequest> {
    let provider = Arc::new(FakeProvider::new(script));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(TodoWrite)).unwrap();
    let runtime = Runtime::new(provider.clone(), Arc::new(registry), config);
    let (sender, _) = tokio::sync::mpsc::channel(1);
    runtime
        .run("go", log, sender, Default::default())
        .await
        .unwrap();
    provider.requests()
}

fn config() -> RunConfig {
    RunConfig::new("fake-1", "/repo".into())
}

fn reminders(request: &ModelRequest) -> Vec<&str> {
    request
        .messages
        .iter()
        .filter_map(|m| match m {
            ModelMessage::User { content } if content.starts_with("<system-reminder>") => {
                Some(content.as_str())
            }
            _ => None,
        })
        .collect()
}

fn todos(content: &str, status: &str) -> FakeTurn {
    calls_tool(
        "todo_write",
        json!({"items": [{"id": "1", "content": content, "status": status}]}),
    )
}

#[tokio::test]
async fn a_quiet_run_has_no_reminder() {
    let requests = run(config(), vec![says("hi")], &mut MemoryLog::default()).await;
    assert!(reminders(&requests[0]).is_empty());
}

#[tokio::test]
async fn the_todo_list_rides_at_the_end_and_only_the_latest_one() {
    let mut log = MemoryLog::default();
    let script = vec![
        todos("write the parser", "pending"),
        todos("test the parser", "in_progress"),
        says("done"),
    ];
    let requests = run(config(), script, &mut log).await;

    let last = &requests[2];
    let found = reminders(last);
    assert_eq!(
        found.len(),
        1,
        "earlier reminders must not pile up: {found:?}"
    );
    assert!(found[0].contains("test the parser"));
    assert!(!found[0].contains("write the parser"));
    assert_eq!(
        last.messages.last(),
        Some(&ModelMessage::User {
            content: found[0].into()
        })
    );
    // Everything before the reminder is unchanged, so the cache still applies.
    let earlier = &requests[1].messages;
    let stable = earlier.len() - 1;
    assert_eq!(&last.messages[..stable], &earlier[..stable]);

    // What the model saw is on record.
    let recorded = log
        .events()
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ContextReminder { .. }))
        .count();
    assert_eq!(recorded, 2);
}

#[tokio::test]
async fn a_rejected_or_finished_list_is_not_repeated() {
    let script = vec![todos("real", "pending"), todos("", "pending"), says("ok")];
    let requests = run(config(), script, &mut MemoryLog::default()).await;
    assert!(reminders(&requests[2])[0].contains("real"));

    let script = vec![todos("real", "completed"), says("ok")];
    let requests = run(config(), script, &mut MemoryLog::default()).await;
    assert!(reminders(&requests[1]).is_empty());
}

#[tokio::test]
async fn it_warns_about_the_mode_and_the_last_turns() {
    let mut plan = config();
    plan.mode = PermissionMode::Plan;
    let requests = run(plan, vec![says("hi")], &mut MemoryLog::default()).await;
    assert!(reminders(&requests[0])[0].contains("PLAN mode"));

    let mut short = config();
    short.max_turns = 1;
    let requests = run(short, vec![says("hi")], &mut MemoryLog::default()).await;
    assert!(reminders(&requests[0])[0].contains("last turn"));
}

#[tokio::test]
async fn the_skill_manifest_joins_the_prefix_before_the_instructions() {
    let mut with_skills = config();
    with_skills.skill_manifest = Some("- deploy: how to ship".into());
    with_skills.instructions = Some(forge::agent::instructions::Instructions {
        paths: vec!["AGENTS.md".into()],
        text: "prefer tabs".into(),
    });
    let requests = run(with_skills, vec![says("hi")], &mut MemoryLog::default()).await;
    let ModelMessage::System { content } = &requests[0].messages[0] else {
        panic!("no system message");
    };
    let skills = content.find("how to ship").unwrap();
    assert!(skills < content.find("prefer tabs").unwrap());
}
