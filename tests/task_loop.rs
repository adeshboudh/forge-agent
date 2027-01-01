//! What the loop and the tools make of background tasks.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use forge::agent::events::{Event, EventPayload, StopReason};
use forge::agent::reminders::{stale_check, unfinished};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::providers::provider::{ModelMessage, ModelRequest};
use forge::security::permissions::PermissionMode;
use forge::session::{EventLog, MemoryLog};
use forge::tasks::{MAX_WAKES, Tasks, wakes_in_a_row};
use forge::tools::bash::{Bash, BashOrTask};
use forge::tools::registry::ToolRegistry;
use forge::tools::stop_task::StopTask;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn tasks(dir: &Path) -> Tasks {
    Tasks::new(dir, "s1", PathBuf::from(env!("CARGO_BIN_EXE_forge")))
}

fn runtime(dir: &Path, provider: &Arc<FakeProvider>, mode: PermissionMode, woken: bool) -> Runtime {
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(BashOrTask(tasks(dir)))).unwrap();
    registry.register(Arc::new(StopTask(tasks(dir)))).unwrap();
    let mut config = RunConfig::new("fake-1", dir.into());
    config.tasks = Some(tasks(dir));
    config.mode = mode;
    config.woken = woken;
    config.artifacts_dir = Some(dir.join("s1/artifacts"));
    Runtime::new(provider.clone(), Arc::new(registry), config)
}

async fn run(runtime: &Runtime, log: &mut MemoryLog) -> StopReason {
    let (render, _) = tokio::sync::mpsc::channel(1);
    runtime.run("go", log, render, CancellationToken::new()).await.unwrap()
}

async fn over(dir: &Path, id: &str) {
    for _ in 0..1000 {
        if tasks(dir).list().iter().any(|t| t.id == id && !t.is_running()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{id} did not end");
}

fn background(command: &str) -> Value {
    json!({"command": command, "background": true})
}

fn ends(log: &MemoryLog) -> usize {
    log.events().iter().filter(|e| matches!(e.payload, EventPayload::TaskEnd { .. })).count()
}

fn user_texts(request: &ModelRequest) -> Vec<String> {
    let texts = request.messages.iter().filter_map(|m| match m {
        ModelMessage::User { content } => Some(content.clone()),
        _ => None,
    });
    texts.collect()
}

#[tokio::test]
async fn the_end_of_a_task_is_told_once_with_its_last_lines() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("bash", background("echo one; echo two; exit 7")),
        calls_tool("bash", json!({"command": "sleep 1"})),
        says("done"),
        says("again"),
    ]));
    let mut log = MemoryLog::default();
    let runtime = runtime(dir.path(), &provider, PermissionMode::Auto, false);
    assert_eq!(run(&runtime, &mut log).await, StopReason::FinalResponse);
    run(&runtime, &mut log).await;
    assert_eq!(ends(&log), 1);
    let requests = provider.requests();
    let told: Vec<String> = user_texts(&requests[2]).into_iter().filter(|t| t.contains("t1 ended")).collect();
    assert!(told[0].contains("exit code 7") && told[0].ends_with("one\ntwo"), "{told:?}");
    assert!(told[0].starts_with("[From forge, not typed by the user.]"));
    assert_eq!(user_texts(&requests[3]).iter().filter(|t| t.contains("t1 ended")).count(), 1);
}

#[tokio::test]
async fn a_woken_run_has_no_user_message_and_asks_nothing_when_nothing_is_new() {
    let dir = tempfile::tempdir().unwrap();
    let start = vec![calls_tool("bash", background("sleep 0.5; echo x")), says("waiting"), says("seen")];
    let provider = Arc::new(FakeProvider::new(start));
    let mut log = MemoryLog::default();
    run(&runtime(dir.path(), &provider, PermissionMode::Auto, false), &mut log).await;
    assert_eq!(ends(&log), 0);
    let reminded = user_texts(&provider.requests()[1]).pop().unwrap();
    assert!(reminded.contains("- t1 `sleep 0.5; echo x`"), "{reminded}");
    over(dir.path(), "t1").await;

    let woken = runtime(dir.path(), &provider, PermissionMode::Auto, true);
    assert_eq!(run(&woken, &mut log).await, StopReason::FinalResponse);
    assert_eq!((ends(&log), provider.requests().len(), wakes_in_a_row(log.events())), (1, 3, 1));
    let said = log.events().iter().filter(|e| matches!(e.payload, EventPayload::UserMessage { .. })).count();
    assert_eq!(said, 1);
    // Another screen was faster.
    assert_eq!(run(&woken, &mut log).await, StopReason::FinalResponse);
    assert_eq!((provider.requests().len(), wakes_in_a_row(log.events())), (3, 2));
    assert!(MAX_WAKES == 10);
}

#[tokio::test]
async fn a_background_command_is_judged_like_any_other() {
    let dir = tempfile::tempdir().unwrap();
    for (mode, command) in [(PermissionMode::Plan, "touch made"), (PermissionMode::Auto, "rm -r src")] {
        let provider = Arc::new(FakeProvider::new(vec![calls_tool("bash", background(command)), says("no")]));
        let mut log = MemoryLog::default();
        run(&runtime(dir.path(), &provider, mode, false), &mut log).await;
        assert!(log.events().iter().any(|e| matches!(e.payload, EventPayload::ToolResult { ok: false, .. })));
    }
    assert!(tasks(dir.path()).list().is_empty(), "nothing was started");
}

#[tokio::test]
async fn the_agent_stops_a_task_and_a_time_limit_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("bash", json!({"command": "ls", "background": true, "timeout_seconds": 5})),
        calls_tool("bash", background("sleep 100")),
        calls_tool("stop_task", json!({"task": "t1"})),
        says("done"),
    ]));
    let mut log = MemoryLog::default();
    run(&runtime(dir.path(), &provider, PermissionMode::Auto, false), &mut log).await;
    let results: Vec<(bool, String)> = log
        .events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolResult { ok, output, error, .. } => {
                Some((*ok, output.clone().or(error.clone()).unwrap()))
            }
            _ => None,
        })
        .collect();
    assert!(!results[0].0 && results[0].1.contains("no time limit"), "{results:?}");
    assert!(results[2].0 && results[2].1.contains("t1 is stopped"), "{results:?}");
}

#[test]
fn only_an_agent_with_tasks_sees_the_option() {
    let schema = |registry: ToolRegistry| serde_json::to_string(&registry.schemas()[0].parameters).unwrap();
    let (mut with, mut without) = (ToolRegistry::default(), ToolRegistry::default());
    with.register(Arc::new(BashOrTask(tasks(Path::new("/x"))))).unwrap();
    without.register(Arc::new(Bash)).unwrap();
    assert!(schema(with).contains("background"));
    assert!(!schema(without).contains("background"));
}

/// Starting a check proves nothing; its end does, if no file changed since.
#[test]
fn a_check_in_the_background_counts_when_it_has_passed() {
    let call = |id: &str, tool: &str, args: Value| {
        let result = EventPayload::ToolResult {
            id: id.into(), ok: true, output: None, error: None, duration_ms: 1, truncated: false, site: None,
            pictures: Vec::new(),
        };
        [EventPayload::ToolCall { id: id.into(), tool: tool.into(), args }, result]
    };
    let end = |code| EventPayload::TaskEnd {
        task: "t1".into(), command: "cargo test".into(), exit_code: Some(code), outcome: String::new(), duration_ms: 1,
        log: String::new(), tail: String::new(), person: false,
    };
    let history = |payloads: Vec<EventPayload>| -> Vec<Event> {
        let mut log = MemoryLog::default();
        payloads.into_iter().for_each(|p| { log.append(1, p).unwrap(); });
        log.events().to_vec()
    };
    let done = json!({"items": [{"id": "1", "task": "x", "content": "x", "status": "completed", "check": "cargo test"}]});
    let started = || call("a", "bash", background("cargo test")).to_vec();
    let edited = || call("b", "edit_file", json!({"path": "src/a.rs"})).to_vec();

    assert!(stale_check(&history(started()), &done).is_some(), "only started");
    assert!(stale_check(&history([started(), vec![end(0)]].concat()), &done).is_none());
    assert!(stale_check(&history([started(), vec![end(1)]].concat()), &done).is_some());
    let changed = history([started(), edited(), vec![end(0)]].concat());
    assert!(stale_check(&changed, &done).is_some(), "it may have tested the old file");
    assert!(unfinished(&changed).iter().any(|f| f.contains("after your last test run")));
    assert!(unfinished(&history([started(), vec![end(1)]].concat())).iter().any(|f| f.contains("failed")));
    assert!(unfinished(&history(started())).is_empty());
}

/// A password is the person's to type, whatever the mode allows.
#[tokio::test]
async fn administrator_rights_are_refused_in_every_mode() {
    for mode in [PermissionMode::Work, PermissionMode::Auto, PermissionMode::Bypass] {
        for command in ["sudo ls", "cd x && /usr/bin/sudo -n ls", "bash -c 'sudo ls'", "env A=1 pkexec ls"] {
            let dir = tempfile::tempdir().unwrap();
            let provider = Arc::new(FakeProvider::new(vec![
                calls_tool("bash", json!({"command": command})),
                says("please run it"),
            ]));
            let mut log = MemoryLog::default();
            run(&runtime(dir.path(), &provider, mode, false), &mut log).await;
            let told = log.events().iter().any(|e| match &e.payload {
                EventPayload::ToolResult { ok: false, error: Some(why), .. } => why.contains("they type `!`"),
                _ => false,
            });
            assert!(told, "{mode:?} {command}: {:?}", log.events());
        }
    }
}

/// A command that a call waits for answers as it always did, and leaves no task.
#[tokio::test]
async fn a_command_in_the_chat_is_no_task() {
    let dir = tempfile::tempdir().unwrap();
    let long = "for i in $(seq 3000); do echo line $i; done; exit 3";
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("bash", json!({"command": "echo hi; echo err >&2"})),
        calls_tool("bash", json!({"command": long})),
        calls_tool("bash", json!({"command": "sleep 60 & echo $!; sleep 60", "timeout_seconds": 1})),
        says("done"),
    ]));
    let mut log = MemoryLog::default();
    run(&runtime(dir.path(), &provider, PermissionMode::Auto, false), &mut log).await;
    let said: Vec<String> = log
        .events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolResult { output, error, .. } => output.clone().or(error.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(said[0], "exit code 0\nhi\nerr\n");
    assert!(said[1].starts_with("exit code 3\nline 1\n") && said[1].contains("Full output: "), "{}", said[1]);
    assert!(said[1].trim_end().ends_with("line 3000"));
    assert!(said[2].starts_with("timed out after 1s and was killed"), "{}", said[2]);
    let pid = said[2].lines().nth(1).unwrap();
    assert!(!Path::new(&format!("/proc/{pid}/cmdline")).exists() || cfg!(not(target_os = "linux")), "{pid} lives");
    assert!(tasks(dir.path()).list().is_empty());
    assert_eq!(ends(&log), 0);
}

/// Cancelling the run ends the command too, unless it was moved before.
#[tokio::test]
async fn a_cancelled_call_takes_its_command_with_it_but_not_a_moved_one() {
    for moved in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let provider =
            Arc::new(FakeProvider::new(vec![calls_tool("bash", json!({"command": "sleep 30"})), says("ok")]));
        let runtime = runtime(dir.path(), &provider, PermissionMode::Auto, false);
        let mut log = MemoryLog::default();
        let cancel = CancellationToken::new();
        let (render, _) = tokio::sync::mpsc::channel(1);
        let person = async {
            let task = loop {
                match tasks(dir.path()).list().pop() {
                    Some(task) if task.dir.join("output.log").exists() => break task,
                    _ => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            };
            assert!(task.is_attached());
            if moved {
                tasks(dir.path()).detach(&task).unwrap();
            } else {
                cancel.cancel();
            }
        };
        let (reason, ()) = tokio::join!(runtime.run("go", &mut log, render, cancel.clone()), person);
        reason.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let left = tasks(dir.path()).list();
        assert_eq!(left.iter().filter(|t| t.is_running()).count(), usize::from(moved), "{left:?}");
        if moved {
            tasks(dir.path()).stop("t1").await.unwrap();
        }
    }
}
