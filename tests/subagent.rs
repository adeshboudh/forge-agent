//! `spawn_subagent`: a second agent, read-only, with its own session log.

use std::path::Path;
use std::sync::Arc;

use forge::agent::events::{EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::agents::profile;
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::session::store::read_events;
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::subagent::SpawnSubagent;
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn profiles(dir: &Path, files: &[(&str, &str)]) -> Vec<profile::Profile> {
    let folder = dir.join("agents");
    std::fs::create_dir_all(&folder).unwrap();
    for (name, text) in files {
        std::fs::write(folder.join(format!("{name}.md")), text).unwrap();
    }
    let loaded = profile::load(&folder);
    assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
    loaded.profiles
}

const EXPLORER: &str = "---\ndescription: finds things in the code\n---\nLook, do not touch.\n";

struct Ran {
    parent: MemoryLog,
    provider: Arc<FakeProvider>,
    sessions: std::path::PathBuf,
}

async fn run(files: &[(&str, &str)], script: Vec<forge::providers::fake::FakeTurn>) -> Ran {
    let dir = tempfile::tempdir().unwrap().keep();
    let sessions = dir.join("sessions");
    let provider = Arc::new(FakeProvider::new(script));
    let spawn = SpawnSubagent::new(
        provider.clone(),
        sessions.clone(),
        "p1".into(),
        profiles(&dir, files),
    )
    .expect("a native profile exists");
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(spawn)).unwrap();
    let config = RunConfig::new("fake-1", dir.clone());
    let runtime = Runtime::new(provider.clone(), Arc::new(registry), config);
    let mut parent = MemoryLog::default();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    let reason = runtime
        .run("find it", &mut parent, sender, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reason, StopReason::FinalResponse);
    Ran {
        parent,
        provider,
        sessions,
    }
}

fn spawn(profile: &str) -> forge::providers::fake::FakeTurn {
    calls_tool(
        "spawn_subagent",
        json!({"profile": profile, "brief": "where is main?"}),
    )
}

fn result_of(log: &MemoryLog) -> (bool, String) {
    log.events()
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::ToolResult {
                ok, output, error, ..
            } => Some((*ok, output.clone().or(error.clone()).unwrap_or_default())),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn the_child_runs_in_its_own_log_and_the_parent_gets_only_its_report() {
    let ran = run(
        &[("explorer", EXPLORER)],
        vec![
            spawn("explorer"),
            says("main is in src/main.rs"),
            says("done"),
        ],
    )
    .await;

    // The report is the call's result, and nothing else of the child's work.
    let (ok, text) = result_of(&ran.parent);
    assert!(ok, "{text}");
    assert_eq!(text, "main is in src/main.rs");

    // The parent's log says a sub-agent began, before the call's result, with
    // the call it belongs to.
    let events = ran.parent.events();
    let start = events
        .iter()
        .position(|e| matches!(e.payload, EventPayload::SubagentStart { .. }))
        .expect("subagent.start is logged");
    let result = events
        .iter()
        .position(|e| matches!(e.payload, EventPayload::ToolResult { .. }))
        .unwrap();
    assert!(start < result);
    let EventPayload::SubagentStart {
        call_id,
        session,
        profile,
        brief,
    } = &events[start].payload
    else {
        unreachable!()
    };
    assert_eq!(
        (session.as_str(), profile.as_str()),
        ("p1-sub-1", "explorer")
    );
    assert_eq!(brief, "where is main?");
    assert!(
        matches!(&events[start - 1].payload, EventPayload::ToolCall { id, .. } if id == call_id)
    );

    // The child has a session of its own, ended well, and its first message
    // carries the profile's instructions and the brief, not the parent's task.
    let child = read_events(&forge::session::store::log_path(&ran.sessions, "p1-sub-1")).unwrap();
    assert!(matches!(
        child.last().unwrap().payload,
        EventPayload::RunEnd {
            reason: StopReason::FinalResponse
        }
    ));
    let first = child
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::UserMessage { text } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    assert!(first.contains("Look, do not touch.") && first.contains("where is main?"));
    assert!(!first.contains("find it"));
}

#[tokio::test]
async fn the_child_is_offered_read_tools_only_and_cannot_start_another() {
    let ran = run(
        &[("explorer", EXPLORER)],
        vec![spawn("explorer"), says("ok"), says("done")],
    )
    .await;
    let requests = ran.provider.requests();
    assert_eq!(requests.len(), 3, "parent, child, parent");
    let names =
        |i: usize| -> Vec<String> { requests[i].tools.iter().map(|t| t.name.clone()).collect() };
    assert_eq!(names(0), ["spawn_subagent"]);
    assert_eq!(
        names(1),
        ["find_files", "grep", "list_directory", "read_file"],
        "no write, no bash, no spawn_subagent"
    );
}

#[tokio::test]
async fn a_profile_that_asks_for_more_or_names_a_model_is_refused_with_the_reason() {
    let writer = "---\ndescription: edits\ntools: read_file, edit_file\n---\nx\n";
    let other = "---\ndescription: elsewhere\nmodel: groq/llama-3\n---\nx\n";
    for (profile, files, why) in [
        ("writer", [("writer", writer)], "edit_file"),
        ("other", [("other", other)], "names its own model"),
    ] {
        let ran = run(&files, vec![spawn(profile), says("done")]).await;
        let (ok, text) = result_of(&ran.parent);
        assert!(!ok && text.contains(why), "{text}");
        assert!(
            !ran.parent
                .events()
                .iter()
                .any(|e| matches!(e.payload, EventPayload::SubagentStart { .. })),
            "a refused spawn starts nothing"
        );
    }
}

#[tokio::test]
async fn an_unknown_profile_lists_the_known_ones_and_each_spawn_gets_a_new_session() {
    let ran = run(
        &[("explorer", EXPLORER)],
        vec![
            spawn("nope"),
            spawn("explorer"),
            says("a"),
            spawn("explorer"),
            says("b"),
            says("done"),
        ],
    )
    .await;
    let results: Vec<(bool, String)> = ran
        .parent
        .events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolResult {
                ok, output, error, ..
            } => Some((*ok, output.clone().or(error.clone()).unwrap_or_default())),
            _ => None,
        })
        .collect();
    assert!(
        !results[0].0 && results[0].1.contains("Available: explorer"),
        "{results:?}"
    );
    assert_eq!(results[1], (true, "a".to_owned()));
    assert_eq!(results[2], (true, "b".to_owned()));
    for id in ["p1-sub-1", "p1-sub-2"] {
        assert!(
            forge::session::store::log_path(&ran.sessions, id).exists(),
            "{id}"
        );
    }
    assert!(!forge::session::store::log_path(&ran.sessions, "p1-sub-3").exists());
}
