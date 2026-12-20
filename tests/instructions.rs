use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::sync::Arc;

use forge::agent::events::EventPayload;
use forge::agent::instructions::{Instructions, load};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, says};
use forge::providers::provider::ModelMessage;
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;

#[test]
fn loads_known_files_in_a_fixed_order() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load(dir.path()), None);

    fs::create_dir(dir.path().join(".agent")).unwrap();
    fs::write(dir.path().join(".agent/SYSTEM.md"), "three").unwrap();
    fs::write(dir.path().join("AGENTS.md"), "one").unwrap();
    fs::write(dir.path().join(".agent/AGENTS.md"), "two").unwrap();

    let found = load(dir.path()).unwrap();
    assert_eq!(
        found.paths,
        ["AGENTS.md", ".agent/AGENTS.md", ".agent/SYSTEM.md"]
    );
    let order: Vec<usize> = ["one", "two", "three"]
        .iter()
        .map(|part| found.text.find(part).unwrap())
        .collect();
    assert!(order.is_sorted(), "{}", found.text);
}

#[cfg(unix)]
#[test]
fn a_symlink_cannot_pull_in_a_secret_or_an_outside_file() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("private"), "outside").unwrap();
    fs::write(dir.path().join(".env"), "KEY=1").unwrap();
    symlink(outside.path().join("private"), dir.path().join("AGENTS.md")).unwrap();
    fs::create_dir(dir.path().join(".agent")).unwrap();
    symlink("../.env", dir.path().join(".agent/AGENTS.md")).unwrap();

    assert_eq!(load(dir.path()), None);
}

#[test]
fn oversized_instructions_are_cut_and_say_so() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "é".repeat(40_000)).unwrap();
    let found = load(dir.path()).unwrap();
    assert!(found.text.len() < 33_000);
    assert!(found.text.contains("[truncated"));
}

fn system_of(messages: &[ModelMessage]) -> &str {
    match &messages[0] {
        ModelMessage::System { content } => content,
        other => panic!("expected system, got {other:?}"),
    }
}

#[tokio::test]
async fn they_join_the_prefix_and_stay_fixed_for_the_session() {
    let provider = Arc::new(FakeProvider::new(vec![says("a"), says("b")]));
    let mut runtime = Runtime::new(
        provider.clone(),
        Arc::new(ToolRegistry::default()),
        RunConfig::new("fake-1", "/repo".into()),
    );
    let mut log = MemoryLog::default();

    for text in ["prefer tabs", "edited mid-session"] {
        runtime.config.instructions = Some(Instructions {
            paths: vec!["AGENTS.md".into()],
            text: text.into(),
        });
        let (sender, _) = tokio::sync::mpsc::channel(1);
        runtime
            .run("go", &mut log, sender, Default::default())
            .await
            .unwrap();
    }

    let requests = provider.requests();
    let first = system_of(&requests[0].messages);
    assert!(first.contains("prefer tabs"));
    assert!(first.contains("cannot change permissions"));
    // Byte-identical, so the provider's cache still hits.
    assert_eq!(first, system_of(&requests[1].messages));

    let recorded = log
        .events()
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::ProjectInstructions { .. }))
        .count();
    assert_eq!(recorded, 1);
}
