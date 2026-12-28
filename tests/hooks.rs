//! The person's hooks (`agent::hooks`) in the real loop, with real programs.
//! The order of events is the thing to read here.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use forge::agent::context::build_messages;
use forge::agent::events::{EventPayload, StopReason};
use forge::agent::hooks::{self, FILE, Hooks};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, says};
use forge::providers::provider::ModelMessage;
use forge::security::permissions::PermissionMode;
use forge::session::{EventLog, MemoryLog};
use forge::tools::bash::Bash;
use forge::tools::registry::ToolRegistry;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Place {
    root: TempDir,
}

impl Place {
    fn new() -> Self {
        let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        fs::create_dir_all(root.path().join("home/.forge-agent")).unwrap();
        fs::create_dir_all(root.path().join("repo")).unwrap();
        Self { root }
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.root.path().join(name)
    }

    fn load(&self, json: &str) -> Result<Hooks, String> {
        fs::write(self.path("home").join(FILE), json).unwrap();
        hooks::load(&self.path("home"), &self.path("repo"))
    }

    async fn run(
        &self,
        hooks: Value,
        turns: Vec<FakeTurn>,
        set: impl FnOnce(&mut RunConfig),
    ) -> MemoryLog {
        let mut registry = ToolRegistry::default();
        registry.register(Arc::new(Bash)).unwrap();
        let mut config = RunConfig::new("fake", self.path("repo"));
        config.mode = PermissionMode::Sandbox;
        config.hooks = self.load(&hooks.to_string()).unwrap();
        set(&mut config);
        let mut log = MemoryLog::default();
        let (sender, _) = tokio::sync::mpsc::channel(1);
        let provider = Arc::new(FakeProvider::new(turns));
        Runtime::new(provider, Arc::new(registry), config)
            .run("go", &mut log, sender, Default::default())
            .await
            .unwrap();
        log
    }
}

fn sh(script: &str) -> Value {
    json!({"run": ["sh", "-c", script]})
}

fn bash(command: &str) -> FakeTurn {
    calls_tool("bash", json!({"command": command}))
}

/// The run as short lines, without the events that do not matter here.
fn trace(log: &MemoryLog) -> Vec<String> {
    log.events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolCall { tool, .. } => Some(format!("call {tool}")),
            EventPayload::ToolResult { ok, .. } => Some(format!("result ok={ok}")),
            EventPayload::AssistantMessage { text, .. } => Some(format!("says {text}")),
            EventPayload::HookRun {
                on,
                exit_code,
                error,
                told,
                ..
            } => Some(match error {
                Some(why) => format!("{on} broke: {why}"),
                None => format!("{on} exit={} told={told}", exit_code.unwrap()),
            }),
            EventPayload::RunOpen { facts } => Some(format!("open {}", facts.join(" "))),
            EventPayload::RunEnd { reason } => Some(format!("end {reason:?}")),
            _ => None,
        })
        .collect()
}

fn result(log: &MemoryLog) -> String {
    log.events()
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::ToolResult { output, error, .. } => output.clone().or(error.clone()),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn a_failing_tool_hook_joins_the_result_of_its_call() {
    let p = Place::new();
    let hooks = json!({"PostToolUse": [sh("cat > ../seen; echo unused variable x; exit 1")]});
    let log = p
        .run(hooks, vec![bash("echo hi"), says("done")], |_| {})
        .await;
    assert_eq!(
        trace(&log),
        [
            "call bash",
            "PostToolUse exit=1 told=true",
            "result ok=true",
            "says done",
            "end FinalResponse"
        ]
    );
    let result = result(&log);
    assert!(result.starts_with("exit code 0\nhi"), "{result}");
    assert!(result.contains("failed with exit code 1") && result.contains("unused variable x"));

    let seen: Value = serde_json::from_slice(&fs::read(p.path("seen")).unwrap()).unwrap();
    assert_eq!(seen["event"], "PostToolUse");
    assert_eq!(seen["tool"], "bash");
    assert_eq!(seen["args"]["command"], "echo hi");
    assert_eq!(seen["output"], "exit code 0\nhi\n");
}

#[tokio::test]
async fn a_tool_hook_is_silent_when_content_and_runs_only_where_it_should() {
    let p = Place::new();
    let mark = |name: &str| sh(&format!("echo noise; echo x >> ../{name}"));
    let mut other = mark("other");
    other["tools"] = json!(["edit_file"]);
    let hooks = json!({"PostToolUse": [mark("every"), other]});
    let turns = vec![bash("true"), bash("exit 3"), says("done")];
    let log = p.run(hooks, turns, |_| {}).await;
    assert!(!result(&log).contains("noise"));
    let ran = fs::read_to_string(p.path("every")).unwrap();
    assert_eq!(ran, "x\n", "for the call that worked, not the failed one");
    assert!(!p.path("other").exists());
}

#[tokio::test]
async fn a_stop_hook_sends_the_model_back_until_the_check_passes() {
    let p = Place::new();
    let hooks = json!({"Stop": [sh("test -f fixed || { echo 1 test failed; exit 101; }")]});
    let turns = vec![says("done"), bash("touch fixed"), says("really done")];
    let log = p.run(hooks, turns, |_| {}).await;
    assert_eq!(
        trace(&log),
        [
            "says done",
            "Stop exit=101 told=true",
            "call bash",
            "result ok=true",
            "says really done",
            "Stop exit=0 told=false",
            "end FinalResponse"
        ]
    );
    // Still there turns later, and after a resume, which reads the same log.
    let told = build_messages(log.events()).into_iter().any(|m| {
        matches!(m, ModelMessage::User { content }
            if content.contains("1 test failed") && content.contains("not typed by the user"))
    });
    assert!(told);
}

#[tokio::test]
async fn a_check_that_never_passes_does_not_trap_the_model() {
    let p = Place::new();
    let hooks = json!({"Stop": [sh("exit 1")]});
    let turns = (1..=6).map(|n| says(&format!("{n}"))).collect();
    let log = p.run(hooks, turns, |_| {}).await;
    let trace = trace(&log);
    let sent = trace.iter().filter(|l| l.ends_with("told=true")).count();
    assert_eq!(sent, 3, "{trace:#?}");
    assert_eq!(trace[trace.len() - 3], "Stop exit=1 told=false");
    // Forge says so itself: the model's last word was "done".
    assert!(trace[trace.len() - 2].contains("failed when it last ran"));
    assert_eq!(trace[trace.len() - 1], "end FinalResponse");
}

#[tokio::test]
async fn with_no_turn_left_the_run_ends_and_says_what_failed() {
    let p = Place::new();
    let hooks = json!({"Stop": [sh("exit 1")]});
    let log = p.run(hooks, vec![says("done")], |c| c.max_turns = 1).await;
    let trace = trace(&log);
    assert_eq!(trace[1], "Stop exit=1 told=false");
    assert!(trace[2].starts_with("open "), "{trace:#?}");
}

#[tokio::test]
async fn a_hook_that_breaks_is_recorded_and_the_model_is_not_blamed() {
    let p = Place::new();
    let slow = json!({"run": ["sh", "-c", "sleep 30"], "timeout_seconds": 1});
    let started = Instant::now();
    let log = p
        .run(
            json!({"Stop": [slow, sh("kill -9 $$")]}),
            vec![says("done")],
            |_| {},
        )
        .await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        trace(&log),
        [
            "says done",
            "Stop broke: no answer after 1s",
            "Stop broke: killed by a signal",
            "end FinalResponse"
        ]
    );
}

#[tokio::test]
async fn cancelling_ends_a_running_hook() {
    let p = Place::new();
    let mut config = RunConfig::new("fake", p.path("repo"));
    config.hooks = p
        .load(&json!({"Stop": [sh("sleep 30")]}).to_string())
        .unwrap();
    config.time_limit = Some(Duration::from_secs(1));
    let mut log = MemoryLog::default();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    let provider = Arc::new(FakeProvider::new(vec![says("done")]));
    let started = Instant::now();
    let reason = Runtime::new(provider, Arc::new(ToolRegistry::default()), config)
        .run("go", &mut log, sender, Default::default())
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(reason, StopReason::TimeLimit);
}

#[tokio::test]
async fn plan_mode_runs_no_hook() {
    let p = Place::new();
    let hooks = json!({"Stop": [sh("touch ../ran")], "PostToolUse": [sh("touch ../ran")]});
    p.run(hooks, vec![says("done")], |c| c.mode = PermissionMode::Plan)
        .await;
    assert!(!p.path("ran").exists());
}

/// Otherwise a test hook would be the way around confinement: it runs what the
/// model wrote, and asks nobody.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn hooks_are_confined_when_commands_are() {
    use forge::security::confine::Confine;
    let p = Place::new();
    let confine = match Confine::new(&Default::default(), &p.path("home"), &p.path("repo")) {
        Ok(confine) => Some(Arc::new(confine)),
        Err(why) => return eprintln!("SKIPPED, nothing was checked: {why}"),
    };
    let mut free = sh("cat > ../free");
    free["unconfined"] = true.into();
    let hooks = json!({"Stop": [sh("cat > input; touch ../made"), free]});
    let log = p
        .run(hooks, vec![says("done")], |c| {
            c.confine = confine;
            c.max_turns = 1;
        })
        .await;
    assert!(!p.path("made").exists());
    let input = fs::read_to_string(p.path("repo/input")).unwrap();
    assert!(input.contains("\"answer\":\"done\""), "stdin gets through");
    assert!(p.path("free").exists(), "control: {:#?}", trace(&log));
}

#[test]
fn a_file_that_cannot_be_used_is_an_error() {
    let p = Place::new();
    assert!(
        hooks::load(&p.path("home"), &p.path("repo"))
            .unwrap()
            .stop
            .is_empty()
    );
    fs::write(p.path("repo/check"), "").unwrap();
    let inside = p.path("repo/check");
    let run = |program: &Path| json!({"Stop": [{"run": [program]}]}).to_string();
    for (json, why) in [
        ("{", "hooks.json"),
        (r#"{"stop": []}"#, "unknown field"),
        (
            r#"{"Stop": [{"run": ["true"], "tool": ["bash"]}]}"#,
            "unknown field",
        ),
        (
            r#"{"Stop": [{"run": ["true"], "tools": ["bash"]}]}"#,
            "no \"tools\"",
        ),
        (
            r#"{"PostToolUse": [{"run": ["true"], "tools": []}]}"#,
            "never matches",
        ),
        (r#"{"Stop": [{"run": []}]}"#, "needs a program"),
        (
            r#"{"Stop": [{"run": ["true"], "timeout_seconds": 0}]}"#,
            "timeout",
        ),
        (r#"{"Stop": [{"run": ["./check"]}]}"#, "PATH"),
        (r#"{"Stop": [{"run": ["no-such-program"]}]}"#, "PATH"),
        (&run(&inside), "inside the workspace"),
    ] {
        let error = p.load(json).unwrap_err();
        assert!(error.contains(why), "{json}: {error}");
    }
    let hooks = p
        .load(r#"{"PostToolUse": [{"run": ["true"], "tools": ["edit"]}]}"#)
        .unwrap();
    assert_eq!(hooks.unknown_tools(&["edit_file"]), ["edit"]);
}
