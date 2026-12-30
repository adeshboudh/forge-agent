//! `subagent`: a second agent, read-only, with its own session log.

use std::path::Path;
use std::sync::Arc;

use forge::agent::events::{EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::agents::profile;
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::security::permissions::PermissionMode;
use forge::session::store::read_events;
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::subagent::Subagent;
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
    run_in(PermissionMode::Work, files, script).await
}

async fn run_in(
    mode: PermissionMode,
    files: &[(&str, &str)],
    script: Vec<forge::providers::fake::FakeTurn>,
) -> Ran {
    let dir = tempfile::tempdir().unwrap().keep();
    let sessions = dir.join("sessions");
    let provider = Arc::new(FakeProvider::new(script));
    let spawn = Subagent::new(
        provider.clone(),
        sessions.clone(),
        "p1".into(),
        profiles(&dir, files),
        dir.clone(),
    )
    .expect("a native profile exists");
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(spawn)).unwrap();
    let mut config = RunConfig::new("fake-1", dir.clone());
    config.mode = mode;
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
        "subagent",
        json!({"profile": profile, "brief": "where is main?"}),
    )
}

/// The worker's own words: what came before forge's record of it.
fn words(text: String) -> String {
    text.split("\n\n--- forge's record")
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn raw_result_of(log: &MemoryLog) -> (bool, String) {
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

fn result_of(log: &MemoryLog) -> (bool, String) {
    let (ok, text) = raw_result_of(log);
    (ok, words(text))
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
        ..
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
async fn the_child_is_offered_read_tools_and_asking_only_and_cannot_start_another() {
    let ran = run(
        &[("explorer", EXPLORER)],
        vec![spawn("explorer"), says("ok"), says("done")],
    )
    .await;
    let requests = ran.provider.requests();
    assert_eq!(requests.len(), 3, "parent, child, parent");
    let names =
        |i: usize| -> Vec<String> { requests[i].tools.iter().map(|t| t.name.clone()).collect() };
    assert_eq!(names(0), ["subagent"]);
    assert_eq!(
        names(1),
        ["ask_manager", "find_files", "grep", "list_directory", "read_file"],
        "read tools and a way to ask; no write, no bash, no subagent"
    );
}

#[tokio::test]
async fn a_profile_that_asks_for_more_or_names_a_model_is_refused_with_the_reason() {
    let writer = "---\ndescription: runs\ntools: read_file, bash\n---\nx\n";
    let other = "---\ndescription: elsewhere\nmodel: groq/llama-3\n---\nx\n";
    for (profile, files, why) in [
        ("writer", [("writer", writer)], "bash"),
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
    let results = results_of(&ran.parent);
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

#[tokio::test]
async fn a_worker_that_asks_stops_there_and_its_manager_gets_the_question() {
    let ran = run(
        &[("explorer", EXPLORER)],
        vec![
            spawn("explorer"),
            // The worker asks, and the next line is what it would have done
            // next. It must never be asked for: the stop is the runtime's.
            calls_tool(
                "ask_manager",
                json!({"question": "Two crates define main: which one?"}),
            ),
            says("I will guess the first one"),
            says("manager asks the user"),
        ],
    )
    .await;

    // The manager's call result is the question, with the worker's session.
    let (ok, text) = result_of(&ran.parent);
    assert!(ok, "{text}");
    assert!(text.contains("Two crates define main: which one?"), "{text}");
    assert!(text.contains("p1-sub-1"), "{text}");
    assert!(text.contains("needs an answer"), "{text}");

    // The worker's run ended as paused, with the call's result logged first,
    // and the model was not asked again after it.
    let child = read_events(&forge::session::store::log_path(&ran.sessions, "p1-sub-1")).unwrap();
    assert!(matches!(
        child.last().unwrap().payload,
        EventPayload::RunEnd {
            reason: StopReason::NeedsInput
        }
    ));
    assert!(child.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ToolResult { ok: true, .. }
    )));
    // Three turns were taken: the manager's spawn, the worker's ask, the
    // manager's reply. The unused "guess" line is still there.
    assert_eq!(ran.provider.remaining(), 1, "the worker was not run again");
}

#[tokio::test]
async fn an_empty_question_is_refused_and_the_worker_goes_on() {
    let ran = run(
        &[("explorer", EXPLORER)],
        vec![
            spawn("explorer"),
            calls_tool("ask_manager", json!({"question": "   "})),
            says("found it: src/main.rs"),
            says("done"),
        ],
    )
    .await;
    let (ok, text) = result_of(&ran.parent);
    assert!(ok, "{text}");
    assert_eq!(text, "found it: src/main.rs");
}

fn results_of(log: &MemoryLog) -> Vec<(bool, String)> {
    raw_results_of(log)
        .into_iter()
        .map(|(ok, text)| (ok, words(text)))
        .collect()
}

fn raw_results_of(log: &MemoryLog) -> Vec<(bool, String)> {
    log.events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolResult {
                ok, output, error, ..
            } => Some((*ok, output.clone().or(error.clone()).unwrap_or_default())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_paused_worker_goes_on_with_the_answer_in_the_same_session_and_remembers_its_work() {
    let ran = run(
        &[("explorer", EXPLORER)],
        vec![
            spawn("explorer"),
            calls_tool(
                "ask_manager",
                json!({"question": "Two crates define main: which one?"}),
            ),
            // The manager answers by running the same worker again.
            calls_tool(
                "subagent",
                json!({"resume": "p1-sub-1", "answer": "the first one"}),
            ),
            says("main is in crates/a/src/main.rs"),
            says("done"),
        ],
    )
    .await;

    // Two results: the question, then the finished report.
    let results = results_of(&ran.parent);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(results[0].1.contains("resume \"p1-sub-1\""), "{results:?}");
    assert_eq!(
        results[1],
        (true, "main is in crates/a/src/main.rs".to_owned())
    );

    // One worker, one session: paused, then run again and finished.
    assert!(!forge::session::store::log_path(&ran.sessions, "p1-sub-2").exists());
    let child = read_events(&forge::session::store::log_path(&ran.sessions, "p1-sub-1")).unwrap();
    let ends: Vec<StopReason> = child
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::RunEnd { reason } => Some(*reason),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [StopReason::NeedsInput, StopReason::FinalResponse]);
    let said = child.iter().any(|e| {
        matches!(&e.payload, EventPayload::UserMessage { text } if text.contains("the first one"))
    });
    assert!(said, "the answer is in its log");

    // It saw its own history: the resumed request carries more than the first.
    let requests = ran.provider.requests();
    assert!(
        requests[3].messages.len() > requests[1].messages.len(),
        "{} vs {}",
        requests[3].messages.len(),
        requests[1].messages.len()
    );
}

#[tokio::test]
async fn only_a_paused_worker_of_this_session_can_be_resumed() {
    let ran = run(
        &[("explorer", EXPLORER)],
        vec![
            spawn("explorer"),
            says("found it"),
            // Finished, not paused.
            calls_tool(
                "subagent",
                json!({"resume": "p1-sub-1", "answer": "go"}),
            ),
            // Not this session's.
            calls_tool(
                "subagent",
                json!({"resume": "other-sub-1", "answer": "go"}),
            ),
            // A path, not a name.
            calls_tool(
                "subagent",
                json!({"resume": "p1-sub-../x", "answer": "go"}),
            ),
            says("done"),
        ],
    )
    .await;
    let results = results_of(&ran.parent);
    assert_eq!(results[0], (true, "found it".to_owned()));
    assert!(!results[1].0 && results[1].1.contains("not waiting for an answer"), "{results:?}");
    assert!(!results[2].0 && results[2].1.contains("not one of this session's"), "{results:?}");
    assert!(!results[3].0 && results[3].1.contains("not one of this session's"), "{results:?}");
}

const WRITER: &str = "---\ndescription: edits the files it is given\ntools: read_file, write_file\n---\nDo the change.\n";

fn write_call() -> forge::providers::fake::FakeTurn {
    calls_tool(
        "write_file",
        json!({"path": "made-by-worker.txt", "content": "hi\n"}),
    )
}

/// A writer told which file it may change: what every editing worker needs now.
fn spawn_writer() -> forge::providers::fake::FakeTurn {
    calls_tool(
        "subagent",
        json!({"profile": "writer", "brief": "do it", "files": ["made-by-worker.txt"]}),
    )
}

fn child_events(ran: &Ran) -> Vec<forge::agent::events::Event> {
    read_events(&forge::session::store::log_path(&ran.sessions, "p1-sub-1")).unwrap()
}

#[tokio::test]
async fn a_writer_in_work_mode_changes_the_file_and_the_log_says_the_question_was_answered_for_it() {
    let ran = run(
        &[("writer", WRITER)],
        vec![spawn_writer(), write_call(), says("wrote it"), says("done")],
    )
    .await;
    let (ok, text) = result_of(&ran.parent);
    assert!(ok && text == "wrote it", "{text}");
    let child = child_events(&ran);
    let decisions: Vec<_> = child
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ApprovalDecision { decision, .. } => Some(*decision),
            _ => None,
        })
        .collect();
    assert_eq!(decisions, [forge::agent::events::ApprovalChoice::Allow]);
}

#[tokio::test]
async fn a_writer_is_never_more_permitted_than_its_manager_so_plan_mode_stops_its_edit() {
    let ran = run_in(
        PermissionMode::Plan,
        &[("writer", WRITER)],
        vec![
            spawn_writer(),
            write_call(),
            says("could not"),
            says("done"),
        ],
    )
    .await;
    let child = child_events(&ran);
    let denied = child.iter().any(|e| {
        matches!(&e.payload, EventPayload::ToolResult { ok: false, error, .. }
            if error.as_deref().is_some_and(|t| t.contains("plan mode")))
    });
    assert!(denied, "{child:#?}");
}

#[tokio::test]
async fn the_manager_gets_the_record_beside_the_claim_and_a_claim_with_no_edit_shows_it() {
    // A worker that says it fixed things and changed nothing, then one that did.
    let ran = run(
        &[("writer", WRITER)],
        vec![
            spawn_writer(),
            says("Fixed. All tests pass."),
            spawn_writer(),
            write_call(),
            says("wrote it"),
            says("done"),
        ],
    )
    .await;
    let results = raw_results_of(&ran.parent);
    // The claim is kept word for word, and the record is next to it.
    assert!(results[0].1.starts_with("Fixed. All tests pass."), "{results:?}");
    assert!(results[0].1.contains("files changed: none"), "{results:?}");
    assert!(results[0].1.contains("from its log and not its words"), "{results:?}");
    assert!(
        results[1].1.contains("files changed: made-by-worker.txt (1 edit)"),
        "{results:?}"
    );
    assert!(results[1].1.contains("tool calls: 1, 0 failed"), "{results:?}");
}

// --- the path lock: which files a worker may change -------------------------

fn spawn_with(profile: &str, files: serde_json::Value, locked: serde_json::Value) -> forge::providers::fake::FakeTurn {
    calls_tool(
        "subagent",
        json!({"profile": profile, "brief": "make the test pass", "files": files, "locked": locked}),
    )
}

#[tokio::test]
async fn a_writer_must_be_told_which_files_it_may_change() {
    let ran = run(&[("writer", WRITER)], vec![spawn("writer"), says("done")]).await;
    let (ok, text) = raw_result_of(&ran.parent);
    assert!(!ok && text.contains("files"), "{text}");
    // Refused before it started: no worker session, no file.
    assert!(!forge::session::store::log_path(&ran.sessions, "p1-sub-1").exists());
}

#[tokio::test]
async fn a_list_that_leaves_the_workspace_is_refused_before_the_worker_starts() {
    let ran = run(
        &[("writer", WRITER)],
        vec![spawn_with("writer", json!(["../elsewhere.txt"]), json!([])), says("done")],
    )
    .await;
    let (ok, text) = raw_result_of(&ran.parent);
    assert!(!ok && text.contains("../elsewhere.txt"), "{text}");
    assert!(!forge::session::store::log_path(&ran.sessions, "p1-sub-1").exists());
}

#[tokio::test]
async fn a_write_outside_the_list_is_refused_in_the_workers_log_and_the_file_is_not_made() {
    let ran = run(
        &[("writer", WRITER)],
        vec![
            spawn_with("writer", json!(["allowed.txt"]), json!([])),
            write_call(), // writes made-by-worker.txt: not on the list
            says("could not"),
            says("done"),
        ],
    )
    .await;
    let child = child_events(&ran);
    let refused = child.iter().any(|e| {
        matches!(&e.payload, EventPayload::ToolResult { ok: false, error, .. }
            if error.as_deref().is_some_and(|t| t.contains("made-by-worker.txt") && t.contains("ask_manager")))
    });
    assert!(refused, "{child:#?}");
    let root = ran.sessions.parent().unwrap();
    assert!(!root.join("made-by-worker.txt").exists());
}

#[tokio::test]
async fn a_write_inside_the_list_works_and_the_start_event_records_the_lock() {
    let ran = run(
        &[("writer", WRITER)],
        vec![
            spawn_with("writer", json!(["made-by-worker.txt"]), json!(["tests"])),
            write_call(),
            says("wrote it"),
            says("done"),
        ],
    )
    .await;
    assert!(ran.sessions.parent().unwrap().join("made-by-worker.txt").exists());
    let start = ran
        .parent
        .events()
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::SubagentStart { files, locked, .. } => Some((files.clone(), locked.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(start, (vec!["made-by-worker.txt".to_owned()], vec!["tests".to_owned()]));
}

#[tokio::test]
async fn a_worker_that_is_resumed_keeps_the_same_lock() {
    let asks = || calls_tool("ask_manager", json!({"question": "which one?"}));
    let ran = run(
        &[("writer", WRITER)],
        vec![
            spawn_with("writer", json!(["allowed.txt"]), json!([])),
            asks(),
            calls_tool("subagent", json!({"resume": "p1-sub-1", "answer": "the first"})),
            write_call(), // still not on the list after the resume
            says("could not"),
            says("done"),
        ],
    )
    .await;
    let child = child_events(&ran);
    let refused = child.iter().any(|e| {
        matches!(&e.payload, EventPayload::ToolResult { ok: false, error, .. }
            if error.as_deref().is_some_and(|t| t.contains("made-by-worker.txt")))
    });
    assert!(refused, "{child:#?}");
    assert!(!ran.sessions.parent().unwrap().join("made-by-worker.txt").exists());
}

/// What the model reads when it decides whether to delegate. A worker costs
/// tokens and a second context, so the model starts one only when the user or a
/// skill asks (Codex's rule, from memory of its docs; not re-checked here).
#[tokio::test]
async fn the_model_is_told_to_delegate_only_when_asked() {
    let ran = run(&[("explorer", EXPLORER)], vec![says("done")]).await;
    let requests = ran.provider.requests();
    let tool = requests[0]
        .tools
        .iter()
        .find(|t| t.name == "subagent")
        .unwrap();
    let text = tool.description.to_lowercase();
    assert!(
        text.contains("only when the user asks or a skill says to"),
        "{text}"
    );
    assert!(
        !text.contains("use it when the work needs many reads"),
        "the old invitation to delegate on its own is still there"
    );
}

/// The tool is read-only by its own account, but its worker may edit. Undo has
/// to know the workspace from before the worker started.
#[tokio::test]
async fn the_workspace_is_stored_before_a_worker_starts() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().canonicalize().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        spawn("explorer"),
        says("found"),
        says("done"),
    ]));
    let tool = Subagent::new(
        provider.clone(),
        home.path().join("sessions"),
        "p1".into(),
        profiles(home.path(), &[("explorer", EXPLORER)]),
        work.clone(),
    )
    .unwrap();
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(tool)).unwrap();
    let mut config = RunConfig::new("fake-1", work.clone());
    let snapshots = forge::undo::Snapshots::new(home.path(), &work, "p1").unwrap();
    config.snapshots = Some(Arc::new(snapshots));
    let mut log = MemoryLog::default();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    Runtime::new(provider, Arc::new(registry), config)
        .run("find it", &mut log, sender, CancellationToken::new())
        .await
        .unwrap();
    let order: Vec<&str> = log
        .events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::WorkspaceSnapshot { end: false, .. } => Some("stored"),
            EventPayload::SubagentStart { .. } => Some("worker"),
            EventPayload::WorkspaceSnapshot { end: true, .. } => Some("stored again"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["stored", "worker", "stored again"]);
}

#[tokio::test]
async fn a_worker_follows_the_projects_rules_and_still_not_the_parents_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        spawn("explorer"),
        says("found"),
        says("done"),
    ]));
    let rules = forge::agent::instructions::Instructions {
        paths: vec!["AGENTS.md".into()],
        text: "RULE: never touch the lexer".into(),
    };
    let tool = Subagent::new(
        provider.clone(),
        dir.path().join("sessions"),
        "p1".into(),
        profiles(dir.path(), &[("explorer", EXPLORER)]),
        dir.path().to_owned(),
    )
    .unwrap()
    .with_instructions(Some(rules));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(tool)).unwrap();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    // The parent itself is given none, so the text can only come from the tool.
    let config = RunConfig::new("fake-1", dir.path().to_owned());
    Runtime::new(provider.clone(), Arc::new(registry), config)
        .run("PARENT-TASK", &mut MemoryLog::default(), sender, CancellationToken::new())
        .await
        .unwrap();

    let requests = provider.requests();
    let forge::providers::provider::ModelMessage::System { content } = &requests[1].messages[0]
    else {
        panic!("the system prompt comes first");
    };
    assert!(content.contains("never touch the lexer"), "{content}");
    assert!(!format!("{:?}", requests[1].messages).contains("PARENT-TASK"));
}
