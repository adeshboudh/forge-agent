use std::sync::Arc;

use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, says};
use forge::providers::provider::{ModelMessage, ModelRequest};
use forge::security::permissions::PermissionMode;
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use forge::tools::todo_write::TodoWrite;
use serde_json::{Value, json};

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
        // The gate sends the model back once, because an item is still open.
        says("done, really"),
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
    assert_eq!(recorded, 3);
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

// The finish gate (docs/notes/goals-and-checks.md, part 1).

/// A run in a real temp folder, in bypass mode so that shell commands are not
/// asked about, with the tools the gate reads.
async fn work(
    script: Vec<FakeTurn>,
    tweak: impl FnOnce(&mut RunConfig),
) -> (Vec<ModelRequest>, MemoryLog) {
    use forge::tools::bash::Bash;
    use forge::tools::write_file::WriteFile;
    let dir = tempfile::tempdir().unwrap();
    let mut config = RunConfig::new("fake-1", dir.path().into());
    config.mode = PermissionMode::Bypass;
    tweak(&mut config);
    let provider = Arc::new(FakeProvider::new(script));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(TodoWrite)).unwrap();
    registry.register(Arc::new(Bash)).unwrap();
    registry.register(Arc::new(WriteFile)).unwrap();
    let runtime = Runtime::new(provider.clone(), Arc::new(registry), config);
    let (sender, _) = tokio::sync::mpsc::channel(1);
    let mut log = MemoryLog::default();
    runtime
        .run("go", &mut log, sender, Default::default())
        .await
        .unwrap();
    (provider.requests(), log)
}

fn bash(command: &str) -> FakeTurn {
    calls_tool("bash", json!({ "command": command }))
}

fn write(path: &str) -> FakeTurn {
    calls_tool("write_file", json!({"path": path, "content": "x\n"}))
}

fn end_reason(log: &MemoryLog) -> forge::agent::events::StopReason {
    log.events()
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::RunEnd { reason } => Some(*reason),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn a_final_answer_with_an_open_item_gets_one_more_turn_and_a_note() {
    let script = vec![
        todos("fix it", "in_progress"),
        says("done"),
        says("really done"),
    ];
    let (requests, log) = work(script, |_| {}).await;
    assert_eq!(requests.len(), 3, "one extra request");
    let note = reminders(&requests[2]);
    assert_eq!(note.len(), 1);
    assert!(note[0].contains("final answer, but"), "{note:?}");
    assert!(note[0].contains("1 item(s) on your TODO list"), "{note:?}");
    assert!(
        note[0].contains("fix it"),
        "the list still rides along: {note:?}"
    );
    assert_eq!(
        end_reason(&log),
        forge::agent::events::StopReason::FinalResponse
    );
}

#[tokio::test]
async fn the_gate_speaks_once_so_a_second_answer_ends_the_run() {
    let script = vec![todos("fix it", "pending"), says("a"), says("b"), says("c")];
    let (requests, log) = work(script, |_| {}).await;
    assert_eq!(requests.len(), 3, "the third answer is never asked for");
    assert!(!reminders(&requests[2])[0].is_empty());
    assert_eq!(
        end_reason(&log),
        forge::agent::events::StopReason::FinalResponse
    );
}

#[tokio::test]
async fn a_failed_last_test_run_and_edits_after_a_pass_are_both_facts() {
    let script = vec![bash("echo 1; exit 1 # pytest"), says("done"), says("ok")];
    let (requests, _) = work(script, |_| {}).await;
    assert!(reminders(&requests[2])[0].contains("last test run failed"));

    let script = vec![
        bash("true # pytest"),
        write("a.txt"),
        says("done"),
        says("ok"),
    ];
    let (requests, _) = work(script, |_| {}).await;
    assert!(reminders(&requests[3])[0].contains("after your last test run"));
}

#[tokio::test]
async fn a_clean_finish_is_not_asked_again() {
    // Passing test run after the last edit, list finished: nothing to say.
    let script = vec![
        write("a.txt"),
        bash("true # pytest"),
        todos("fix it", "completed"),
        says("done"),
    ];
    let (requests, _) = work(script, |_| {}).await;
    assert_eq!(requests.len(), 4);
    // And a run that never ran tests is not nagged for it.
    let (requests, _) = work(vec![write("a.txt"), says("done")], |_| {}).await;
    assert_eq!(requests.len(), 2);
}

// Red then green (docs/notes/goals-and-checks.md): a test written in this run
// that never failed proves nothing about the change.

#[tokio::test]
async fn a_new_test_that_never_failed_is_a_fact() {
    let script = vec![
        write("tests/parser_test.rs"),
        bash("true # cargo test"),
        says("done"),
        says("ok"),
    ];
    let (requests, _) = work(script, |_| {}).await;
    assert_eq!(requests.len(), 4, "the gate spoke");
    assert!(
        reminders(&requests[3])[0].contains("no test run failed after you wrote it"),
        "{:?}",
        reminders(&requests[3])
    );
}

#[tokio::test]
async fn a_test_seen_failing_before_it_passed_is_not_a_fact() {
    let script = vec![
        write("tests/parser_test.rs"),
        bash("exit 1 # cargo test"),
        write("src/parser.rs"),
        bash("true # cargo test"),
        says("done"),
    ];
    let (requests, _) = work(script, |_| {}).await;
    assert_eq!(requests.len(), 5, "nothing to say");
}

#[tokio::test]
async fn a_failure_from_before_the_test_was_written_does_not_count_as_red() {
    let script = vec![
        bash("exit 1 # cargo test"),
        write("tests/parser_test.rs"),
        bash("true # cargo test"),
        says("done"),
        says("ok"),
    ];
    let (requests, _) = work(script, |_| {}).await;
    assert!(reminders(&requests[4])[0].contains("no test run failed after you wrote it"));
}

#[tokio::test]
async fn editing_no_test_file_never_asks_for_red() {
    let script = vec![write("src/parser.rs"), bash("true # cargo test"), says("done")];
    let (requests, _) = work(script, |_| {}).await;
    assert_eq!(requests.len(), 3);
}

#[tokio::test]
async fn plan_mode_and_the_last_turn_are_never_gated() {
    let script = vec![todos("fix it", "pending"), says("done")];
    let (requests, _) = work(script, |c| c.mode = PermissionMode::Plan).await;
    assert_eq!(requests.len(), 2);

    // Turn 2 of 2: nobody is left to ask.
    let script = vec![todos("fix it", "pending"), says("done")];
    let (requests, log) = work(script, |c| c.max_turns = 2).await;
    assert_eq!(requests.len(), 2);
    assert_eq!(
        end_reason(&log),
        forge::agent::events::StopReason::FinalResponse
    );
}

// The end-of-run report: forge says what is open, whatever the model said.

fn open_facts(log: &MemoryLog) -> Vec<Vec<String>> {
    log.events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::RunOpen { facts } => Some(facts.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn forge_lists_what_is_open_even_after_the_model_argued_past_the_gate() {
    let script = vec![
        todos("fix it", "pending"),
        says("done"),
        says("really done"),
    ];
    let (requests, log) = work(script, |_| {}).await;
    let open = open_facts(&log);
    assert_eq!(open.len(), 1);
    assert!(open[0][0].contains("TODO list"), "{open:?}");
    // It is written just before run.end, and the model never sees it.
    let kinds: Vec<_> = log
        .events()
        .iter()
        .rev()
        .take(2)
        .map(|e| &e.payload)
        .collect();
    assert!(matches!(kinds[0], EventPayload::RunEnd { .. }));
    assert!(matches!(kinds[1], EventPayload::RunOpen { .. }));
    assert!(
        requests
            .iter()
            .all(|r| !format!("{r:?}").contains("left open"))
    );
}

#[tokio::test]
async fn it_is_said_when_the_turns_run_out_and_not_when_all_is_done_or_planned() {
    // Turn limit reached with a failed test run: the gate has no turn to use.
    let script = vec![bash("exit 1 # pytest"), says("done")];
    let (_, log) = work(script, |c| c.max_turns = 2).await;
    assert_eq!(
        open_facts(&log),
        vec![vec!["Your last test run failed.".to_owned()]]
    );

    let (_, log) = work(vec![says("done")], |_| {}).await;
    assert!(open_facts(&log).is_empty());

    let (_, log) = work(vec![todos("x", "pending"), says("done")], |c| {
        c.mode = PermissionMode::Plan
    })
    .await;
    assert!(open_facts(&log).is_empty());
}

#[tokio::test]
async fn it_is_said_when_the_run_is_cut_off_by_the_turn_limit() {
    // Two turns of work and no answer: the run ends in MaxTurns, not in a
    // final response, and the failed test run is still reported.
    let script = vec![bash("exit 1 # pytest"), bash("true")];
    let (_, log) = work(script, |c| c.max_turns = 2).await;
    assert_eq!(end_reason(&log), forge::agent::events::StopReason::MaxTurns);
    assert_eq!(
        open_facts(&log),
        vec![vec!["Your last test run failed.".to_owned()]]
    );
}

// Steps that carry checks (docs/notes/goals-and-checks.md, part 3).

fn step(id: &str, status: &str, check: Option<&str>) -> Value {
    let mut item = json!({"id": id, "content": format!("step {id}"), "status": status});
    if let Some(command) = check {
        item["check"] = json!(command);
    }
    item
}

fn list(items: Vec<Value>) -> FakeTurn {
    calls_tool("todo_write", json!({ "items": items }))
}

/// Whether each `todo_write` in the log was accepted, in order.
fn accepted(log: &MemoryLog) -> Vec<bool> {
    let mut writes = std::collections::HashSet::new();
    let mut out = Vec::new();
    for event in log.events() {
        match &event.payload {
            EventPayload::ToolCall { id, tool, .. } if tool == "todo_write" => {
                writes.insert(id.clone());
            }
            EventPayload::ToolResult { id, ok, .. } if writes.contains(id) => out.push(*ok),
            _ => {}
        }
    }
    out
}

#[tokio::test]
async fn a_step_cannot_be_completed_until_its_check_has_passed_since_the_last_edit() {
    let done = || list(vec![step("1", "completed", Some("true # pytest"))]);
    let script = vec![
        done(),                // never run: refused
        bash("true # pytest"), // passes
        done(),                // accepted
        says("ok"),
    ];
    let (_, log) = work(script, |_| {}).await;
    assert_eq!(accepted(&log), vec![false, true]);

    // An edit after the pass makes the pass stale.
    let script = vec![
        bash("true # pytest"),
        write("a.txt"),
        done(),
        bash("true # pytest"),
        done(),
        says("ok"),
    ];
    let (_, log) = work(script, |_| {}).await;
    assert_eq!(accepted(&log), vec![false, true]);

    // What a model adds to see the result. All of these succeed; only the first
    // proves that the check did.
    for (command, proves) in [
        ("test -d . && echo PASS", true),
        ("test -d . || echo FAIL", false),
        ("test -d . ; echo PASS", false),
        ("test -d . | cat", false),
        ("test -d . && echo PASS || true", false),
        ("test -d . && sleep 0 &", false),
    ] {
        let done = list(vec![step("1", "completed", Some("test -d ."))]);
        let (_, log) = work(vec![bash(command), done, says("ok")], |_| {}).await;
        assert_eq!(accepted(&log), vec![proves], "{command}");
    }

    // A check that failed does not count.
    let script = vec![bash("exit 1 # pytest"), done(), says("ok")];
    let (_, log) = work(script, |_| {}).await;
    assert_eq!(accepted(&log), vec![false]);
}

#[tokio::test]
async fn the_refusal_names_the_item_and_its_command() {
    let script = vec![
        list(vec![step("7", "completed", Some("make test"))]),
        says("ok"),
    ];
    let (requests, _) = work(script, |_| {}).await;
    let refused = format!("{:?}", requests[1].messages);
    assert!(refused.contains("item 7: `make test`"), "{refused}");
}

#[tokio::test]
async fn a_step_already_completed_stays_so_after_later_edits_and_no_check_means_no_rule() {
    let script = vec![
        bash("true # pytest"),
        list(vec![step("1", "completed", Some("true # pytest"))]),
        write("a.txt"),
        // Same list again, plus a new step with no check: nothing is stale.
        list(vec![
            step("1", "completed", Some("true # pytest")),
            step("2", "completed", None),
        ]),
        says("ok"),
    ];
    let (_, log) = work(script, |_| {}).await;
    assert_eq!(accepted(&log), vec![true, true]);
}

#[tokio::test]
async fn the_system_prompt_asks_for_a_failing_check_first() {
    let requests = run(config(), vec![says("hi")], &mut MemoryLog::default()).await;
    let ModelMessage::System { content } = &requests[0].messages[0] else {
        panic!("no system message");
    };
    for want in [
        "fails because of the problem",
        "as checks",
        "not done or not verified",
    ] {
        assert!(content.contains(want), "{want:?} missing: {content}");
    }
}
