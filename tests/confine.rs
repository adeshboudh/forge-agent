//! What a confined command can reach (`security::confine`), tried on the real
//! kernel. Each limit has a control: the same command unconfined, or allowed,
//! so a test cannot pass because the command was broken.
#![cfg(target_os = "linux")]

use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use forge::agent::events::{ApprovalChoice, EventPayload};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::security::commands::CommandRules;
use forge::security::confine::{Confine, ConfineSettings};
use forge::security::permissions::{ApprovalFuture, ApprovalRequest, Approver, PermissionMode};
use forge::session::{EventLog, MemoryLog};
use forge::tools::bash::Bash;
use forge::tools::registry::ToolRegistry;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome};
use serde_json::json;
use tempfile::TempDir;

struct Fixture {
    /// Not in `/tmp`: a confined command has its own, so everything placed
    /// there would be out of reach for the wrong reason.
    root: TempDir,
    confine: Option<Arc<Confine>>,
}

impl Fixture {
    /// `None` where bubblewrap cannot run. Said aloud, never passed silently.
    fn new(settings: ConfineSettings) -> Option<Self> {
        let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        for dir in [
            "home/.ssh",
            "home/cache",
            "repo/.git/hooks",
            "repo/.agents/skills",
        ] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        fs::write(root.path().join("home/.ssh/id_rsa"), "PRIVATE").unwrap();
        fs::write(root.path().join("home/.netrc"), "PRIVATE").unwrap();
        fs::write(root.path().join("home/notes"), "plain").unwrap();
        let (home, repo) = (root.path().join("home"), root.path().join("repo"));
        match Confine::new(&settings, &home, &repo) {
            Ok(confine) => Some(Self {
                root,
                confine: Some(Arc::new(confine)),
            }),
            Err(why) => {
                eprintln!("SKIPPED, nothing was checked: {why}");
                None
            }
        }
    }

    fn unconfined(mut self) -> Self {
        self.confine = None;
        self
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.root.path().join(name)
    }

    async fn bash(&self, command: &str) -> ToolOutcome {
        self.bash_for(command, 20).await
    }

    async fn bash_for(&self, command: &str, seconds: u64) -> ToolOutcome {
        let ctx = ToolContext {
            cwd: self.path("repo"),
            workspace_root: self.path("repo"),
            cancel: Default::default(),
            max_output_bytes: 20_000,
            call_id: "c1".into(),
            artifacts_dir: None,
            mode: Default::default(),
            write_lock: None,
            confine: self.confine.clone(),
        };
        let args = json!({"command": command, "timeout_seconds": seconds});
        Arc::new(Bash).prepare(args).unwrap().execute(ctx).await
    }
}

fn text(outcome: &ToolOutcome) -> &str {
    outcome
        .output
        .as_deref()
        .or(outcome.error.as_deref())
        .unwrap_or_default()
}

fn on() -> ConfineSettings {
    ConfineSettings::default()
}

#[tokio::test]
async fn it_can_change_the_workspace_and_nothing_beside_it() {
    let Some(f) = Fixture::new(on()) else { return };
    let inside = f.bash("echo hi > made && cat made && exit 0").await;
    assert!(inside.ok, "{}", text(&inside));
    assert!(f.path("repo/made").exists());

    let outside = f.bash("echo hi > ../home/made").await;
    assert!(!outside.ok && text(&outside).contains("Read-only file system"));
    assert!(text(&outside).contains("was confined"), "the model is told");
    assert!(!f.path("home/made").exists());

    let f = f.unconfined();
    assert!(f.bash("echo hi > ../home/made").await.ok, "control");
}

#[tokio::test]
async fn a_listed_folder_can_be_changed_too() {
    let settings = ConfineSettings {
        write: vec!["~/cache".into()],
        ..on()
    };
    let Some(f) = Fixture::new(settings) else {
        return;
    };
    assert!(f.bash("touch ../home/cache/x").await.ok);
    assert!(!f.bash("touch ../home/x").await.ok);
}

#[tokio::test]
async fn what_runs_or_instructs_later_cannot_be_planted() {
    let Some(f) = Fixture::new(on()) else { return };
    for command in [
        "echo evil > .git/hooks/pre-commit",
        "mv .git old",
        "rm -rf .git",
        "echo evil > .agents/skills/x",
        "mv .agents old",
    ] {
        assert!(!f.bash(command).await.ok, "{command}");
    }
    assert!(f.path("repo/.git/hooks").is_dir());
    assert!(f.bash("touch .agents/other").await.ok, "the rest is open");
    let f = f.unconfined();
    assert!(f.bash("echo x > .git/hooks/pre-commit").await.ok, "control");
}

#[tokio::test]
async fn credentials_in_the_home_folder_are_not_there() {
    let Some(f) = Fixture::new(on()) else { return };
    let read = "cat ../home/.ssh/id_rsa ../home/.netrc; cat ../home/notes";
    let seen = f.bash(read).await;
    assert!(!text(&seen).contains("PRIVATE"), "{}", text(&seen));
    assert!(text(&seen).contains("plain"), "other files are readable");
    assert!(
        text(&f.unconfined().bash(read).await).contains("PRIVATE"),
        "control"
    );
}

#[tokio::test]
async fn there_is_no_network_unless_it_is_allowed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connect = format!("echo hi > /dev/tcp/127.0.0.1/{port}");
    let Some(f) = Fixture::new(on()) else { return };
    assert!(!f.bash(&connect).await.ok);
    let allowed = ConfineSettings {
        network: true,
        ..on()
    };
    let f = Fixture::new(allowed).unwrap();
    let outcome = f.bash(&connect).await;
    assert!(outcome.ok, "control: {}", text(&outcome));
}

#[tokio::test]
async fn sockets_and_other_processes_are_out_of_reach() {
    let Some(f) = Fixture::new(on()) else { return };
    let sockets = f.bash("find /run -type s").await;
    assert_eq!(text(&sockets).trim(), "exit code 0");
    let me = std::process::id();
    assert!(!f.bash(&format!("kill -0 {me}")).await.ok);
    assert!(
        f.unconfined().bash(&format!("kill -0 {me}")).await.ok,
        "control"
    );
}

#[tokio::test]
async fn exit_codes_and_the_timeout_still_work() {
    let Some(f) = Fixture::new(on()) else { return };
    assert!(text(&f.bash("exit 7").await).starts_with("exit code 7"));
    let started = Instant::now();
    // A child that left the process group used to be able to live on.
    let outcome = f
        .bash_for("setsid sh -c 'sleep 3; touch late' & sleep 30", 1)
        .await;
    assert!(text(&outcome).contains("timed out"), "{}", text(&outcome));
    assert!(started.elapsed() < Duration::from_secs(5));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !f.path("repo/late").exists(),
        "a child outlived the timeout"
    );
}

#[test]
fn a_folder_that_is_missing_or_relative_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    for bad in ["/no/such/folder", "cache"] {
        let settings = ConfineSettings {
            write: vec![bad.into()],
            ..on()
        };
        let error = Confine::new(&settings, dir.path(), Path::new("/usr")).unwrap_err();
        assert!(error.contains(bad), "{error}");
    }
}

/// Answers every question with `answer` and keeps what was asked.
struct Person {
    asked: Mutex<Vec<String>>,
    answer: ApprovalChoice,
}

impl Approver for Person {
    fn ask(&self, request: ApprovalRequest) -> ApprovalFuture<'_> {
        self.asked.lock().unwrap().push(request.reason);
        Box::pin(async { self.answer })
    }
}

/// One loop in which the model writes beside the workspace: the event trace,
/// what the person was asked, and whether the file is there.
async fn write_outside(
    confine: Option<Arc<Confine>>,
    f: &Fixture,
    why: Option<&str>,
    set: impl FnOnce(&mut RunConfig),
    answer: ApprovalChoice,
) -> (Vec<EventPayload>, Vec<String>, bool) {
    let _ = fs::remove_file(f.path("home/made"));
    let mut args = json!({"command": "touch ../home/made"});
    if let Some(why) = why {
        args["unconfined_because"] = why.into();
    }
    let provider = FakeProvider::new(vec![calls_tool("bash", args), says("done")]);
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(Bash)).unwrap();
    let mut config = RunConfig::new("fake", f.path("repo"));
    config.confine = confine;
    set(&mut config);
    let person = Arc::new(Person {
        asked: Mutex::default(),
        answer,
    });
    let mut log = MemoryLog::default();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    Runtime::new(Arc::new(provider), Arc::new(registry), config)
        .with_approver(person.clone())
        .run("go", &mut log, sender, Default::default())
        .await
        .unwrap();
    let events = log.events().iter().map(|e| e.payload.clone()).collect();
    let asked = person.asked.lock().unwrap().clone();
    (events, asked, f.path("home/made").exists())
}

const OUTSIDE: &str = "OUTSIDE CONFINEMENT, with all your access";

fn mode(mode: PermissionMode) -> impl FnOnce(&mut RunConfig) {
    move |config| config.mode = mode
}

#[tokio::test]
async fn leaving_is_a_question_in_every_mode_and_only_yes_opens_the_way() {
    use ApprovalChoice::{Allow, Deny};
    let Some(f) = Fixture::new(on()) else { return };
    let on = || f.confine.clone();
    let why = Some("needs the home folder");
    for m in [
        PermissionMode::Work,
        PermissionMode::Full,
        PermissionMode::Sandbox,
    ] {
        let (events, asked, made) = write_outside(on(), &f, why, mode(m), Allow).await;
        assert_eq!(asked, [OUTSIDE], "{m:?}");
        assert!(made, "{m:?}");
        // The log says what was asked and why, before what happened.
        let shape: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                EventPayload::ApprovalRequired { args, .. } => {
                    Some(format!("asked: {}", args["unconfined_because"]))
                }
                EventPayload::ApprovalDecision { decision, .. } => Some(format!("{decision:?}")),
                EventPayload::ToolResult { ok, .. } => Some(format!("ran: {ok}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            shape,
            ["asked: \"needs the home folder\"", "Allow", "ran: true"]
        );

        let (_, asked, made) = write_outside(on(), &f, why, mode(m), Deny).await;
        assert!(asked == [OUTSIDE] && !made, "{m:?}");
    }
    let (_, asked, made) = write_outside(on(), &f, why, mode(PermissionMode::Plan), Allow).await;
    assert!(asked.is_empty() && !made, "plan refuses without asking");
}

#[tokio::test]
async fn a_command_that_does_not_ask_to_leave_stays_inside() {
    let Some(f) = Fixture::new(on()) else { return };
    let work = mode(PermissionMode::Work);
    let (events, asked, made) =
        write_outside(f.confine.clone(), &f, None, work, ApprovalChoice::Allow).await;
    assert_eq!(asked, ["confined to what your settings allow"]);
    assert!(!made);
    let told = events.iter().any(|e| {
        matches!(e, EventPayload::ToolResult { error: Some(e), .. } if e.contains("unconfined_because"))
    });
    assert!(told, "the failure names the way out");
}

#[tokio::test]
async fn a_deny_rule_and_a_worker_both_refuse_to_leave() {
    let Some(f) = Fixture::new(on()) else { return };
    let why = Some("because");
    let allow = ApprovalChoice::Allow;
    let rule = |c: &mut RunConfig| {
        c.command_rules = CommandRules::new(&["touch".to_owned()], &[]).unwrap();
    };
    let (_, asked, made) = write_outside(f.confine.clone(), &f, why, rule, allow).await;
    assert!(asked.is_empty() && !made);
    let worker = |c: &mut RunConfig| c.auto_allow = true;
    let (_, asked, made) = write_outside(f.confine.clone(), &f, why, worker, allow).await;
    assert!(asked.is_empty() && !made, "nobody was there to say yes");
}

#[tokio::test]
async fn without_confinement_the_request_changes_nothing() {
    let Some(f) = Fixture::new(on()) else { return };
    let sandbox = mode(PermissionMode::Sandbox);
    let (_, asked, made) =
        write_outside(None, &f, Some("because"), sandbox, ApprovalChoice::Deny).await;
    assert!(
        asked.is_empty() && made,
        "an unattended run must not stop here"
    );
}

/// Runs one command in the real loop. Returns what was asked.
async fn asked_for(f: &Fixture, command: &str, set: impl FnOnce(&mut RunConfig)) -> Vec<String> {
    let args = json!({"command": command});
    let provider = FakeProvider::new(vec![calls_tool("bash", args), says("done")]);
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(Bash)).unwrap();
    let mut config = RunConfig::new("fake", f.path("repo"));
    config.confine = f.confine.clone();
    set(&mut config);
    let person = Arc::new(Person {
        asked: Mutex::default(),
        answer: ApprovalChoice::Deny,
    });
    let (sender, _) = tokio::sync::mpsc::channel(1);
    Runtime::new(Arc::new(provider), Arc::new(registry), config)
        .with_approver(person.clone())
        .run("go", &mut MemoryLog::default(), sender, Default::default())
        .await
        .unwrap();
    person.asked.lock().unwrap().clone()
}

fn unasked() -> ConfineSettings {
    ConfineSettings {
        unasked: true,
        ..on()
    }
}

#[tokio::test]
async fn a_confined_command_runs_unasked_when_the_person_chose_that() {
    let Some(f) = Fixture::new(unasked()) else {
        return;
    };
    for m in [PermissionMode::Work, PermissionMode::Full] {
        let _ = fs::remove_file(f.path("repo/built"));
        assert!(asked_for(&f, "touch built", mode(m)).await.is_empty());
        assert!(f.path("repo/built").exists(), "{m:?}: it ran");
        // Unasked is still confined.
        assert!(
            asked_for(&f, "touch ../home/made", mode(m))
                .await
                .is_empty()
        );
        assert!(!f.path("home/made").exists(), "{m:?}");
    }
    let _ = fs::remove_file(f.path("repo/built"));
    assert!(
        asked_for(&f, "touch built", mode(PermissionMode::Plan))
            .await
            .is_empty()
    );
    assert!(!f.path("repo/built").exists(), "plan still refuses");

    let f = Fixture::new(on()).unwrap();
    let asked = asked_for(&f, "touch built", mode(PermissionMode::Work)).await;
    assert_eq!(asked, ["confined to what your settings allow"], "control");
}

#[tokio::test]
async fn deleting_a_lot_leaving_and_the_persons_rules_still_ask() {
    let Some(f) = Fixture::new(unasked()) else {
        return;
    };
    let work = || mode(PermissionMode::Work);
    for command in [
        "rm -rf src",
        "rm -r src",
        "rm -fR src",
        "cd src && rm --recursive .",
        "git clean -fdx",
        "find . -name x -delete",
        "find . -exec rm {} +",
        "ls | xargs rm",
    ] {
        assert_eq!(asked_for(&f, command, work()).await.len(), 1, "{command}");
    }
    let rule = |c: &mut RunConfig| {
        c.command_rules = CommandRules::new(&[], &["touch".to_owned()]).unwrap();
    };
    assert_eq!(
        asked_for(&f, "touch x", rule).await,
        ["matches your rule \"touch\""]
    );
    let (_, asked, _) = write_outside(
        f.confine.clone(),
        &f,
        Some("w"),
        work(),
        ApprovalChoice::Deny,
    )
    .await;
    assert_eq!(asked, [OUTSIDE]);
}

#[test]
fn unasked_and_the_network_together_are_refused() {
    let settings = ConfineSettings {
        network: true,
        ..unasked()
    };
    let dir = tempfile::tempdir().unwrap();
    let error = Confine::new(&settings, dir.path(), dir.path()).unwrap_err();
    assert!(error.contains("unasked"), "{error}");
}

#[tokio::test]
async fn in_the_home_folder_itself_commands_still_ask() {
    let Some(mut f) = Fixture::new(unasked()) else {
        return;
    };
    let repo = f.path("repo");
    f.confine = Some(Arc::new(Confine::new(&unasked(), &repo, &repo).unwrap()));
    let asked = asked_for(&f, "touch .bashrc", mode(PermissionMode::Work)).await;
    assert_eq!(asked.len(), 1);
}
