//! "Always" in `work` mode: what may be remembered, what it then lets through,
//! and that saving it never loses or breaks the person's settings.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use forge::agent::events::{ApprovalChoice, EventPayload};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::security::allow::Allowed;
use forge::security::commands::CommandRules;
use forge::security::permissions::{ApprovalFuture, ApprovalRequest, Approver, PermissionMode};
use forge::security::settings::{self, FILE};
use forge::session::{EventLog, MemoryLog};
use forge::tools::bash::Bash;
use forge::tools::registry::ToolRegistry;
use forge::tools::write_file::WriteFile;
use serde_json::{Value, json};

/// Says "always" to everything, also where it was not offered: what a careless
/// or hostile client could send.
#[derive(Default)]
struct Always(Mutex<Vec<bool>>);

impl Approver for Always {
    fn ask(&self, request: ApprovalRequest) -> ApprovalFuture<'_> {
        self.0.lock().unwrap().push(request.can_remember);
        Box::pin(async { ApprovalChoice::AllowAlways })
    }
}

struct Place {
    root: tempfile::TempDir,
}

impl Place {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for dir in ["home/.forge-agent", "repo", "other"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        Self { root }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.root.path().canonicalize().unwrap().join(name)
    }
    fn file(&self) -> PathBuf {
        self.path("home").join(FILE)
    }
    fn saved(&self) -> Vec<String> {
        let all = settings::load(&self.path("home")).unwrap();
        all.allow.into_iter().map(|a| a.command).collect()
    }
    /// A new session, as `main` wires it.
    fn allowed(&self, folder: &Path) -> Option<Arc<Allowed>> {
        let home = self.path("home");
        let list = settings::load(&home).unwrap().allow;
        Allowed::new(&home, folder, &list).map(Arc::new)
    }

    /// Runs `calls` in one session. For each question: was "always" offered?
    async fn run(
        &self,
        folder: &str,
        calls: &[(&str, Value)],
        set: impl FnOnce(&mut RunConfig),
    ) -> (Vec<bool>, MemoryLog) {
        let mut replies: Vec<_> = calls.iter().map(|(t, a)| calls_tool(t, a.clone())).collect();
        replies.push(says("done"));
        let mut registry = ToolRegistry::default();
        registry.register(Arc::new(Bash)).unwrap();
        registry.register(Arc::new(WriteFile)).unwrap();
        let mut config = RunConfig::new("fake", self.path(folder));
        config.allowed = self.allowed(&self.path(folder));
        set(&mut config);
        let person = Arc::new(Always::default());
        let mut log = MemoryLog::default();
        let (sender, _) = tokio::sync::mpsc::channel(1);
        Runtime::new(Arc::new(FakeProvider::new(replies)), Arc::new(registry), config)
            .with_approver(person.clone())
            .run("go", &mut log, sender, Default::default())
            .await
            .unwrap();
        let asked = person.0.lock().unwrap().clone();
        (asked, log)
    }
}

fn bash(command: &str) -> (&'static str, Value) {
    ("bash", json!({ "command": command }))
}

fn remembered(log: &MemoryLog) -> Vec<(ApprovalChoice, bool)> {
    log.events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ApprovalDecision {
                decision,
                remembered,
                ..
            } => Some((*decision, *remembered)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_always_holds_in_this_session_and_the_next_in_this_folder_only() {
    let p = Place::new();
    let (asked, log) = p
        .run("repo", &[bash("echo a"), bash("echo a"), bash(" echo a\n")], |_| {})
        .await;
    assert_eq!(asked, [true], "asked once, then remembered");
    // The log keeps two words for an answer: `always` is `allow` plus this.
    assert_eq!(remembered(&log), [(ApprovalChoice::Allow, true)]);
    assert_eq!(p.saved(), ["echo a"]);

    let (asked, _) = p.run("repo", &[bash("echo a")], |_| {}).await;
    assert!(asked.is_empty(), "the next session knows it");
    let (asked, _) = p.run("other", &[bash("echo a")], |_| {}).await;
    assert_eq!(asked, [true], "another folder does not");
}

#[tokio::test]
async fn anything_added_to_an_allowed_command_asks_again() {
    let p = Place::new();
    p.run("repo", &[bash("echo a")], |_| {}).await;
    for more in [
        "echo a b",
        "echo a && echo b",
        "echo a; echo b",
        "echo a | cat",
        "echo a > file",
        "echo a $(echo b)",
        "X=1 echo a",
        "echo  a",
    ] {
        let (asked, _) = p.run("repo", &[bash(more)], |_| {}).await;
        assert_eq!(asked.len(), 1, "{more}");
    }
}

#[tokio::test]
async fn what_must_ask_every_time_is_not_saved_whatever_the_client_answers() {
    let p = Place::new();
    let ask_rule = |c: &mut RunConfig| {
        c.command_rules = CommandRules::new(&[], &["echo".to_owned()]).unwrap();
    };
    let write = ("write_file", json!({"path": "x", "content": "y"}));
    let (destructive, log) = p.run("repo", &[bash("rm -f x"), write], |_| {}).await;
    assert_eq!(destructive, [false, false]);
    // A yes all the same, for this once.
    assert_eq!(remembered(&log), [(ApprovalChoice::Allow, false); 2]);
    let (ruled, _) = p.run("repo", &[bash("echo a")], ask_rule).await;
    assert_eq!(ruled, [false]);
    assert!(p.saved().is_empty() && !p.file().exists());

    // And an entry written by hand does not get past them either.
    let folder = p.path("repo");
    let entry = |c: &str| json!({"command": c, "folder": folder});
    let text = json!({"bash": {"allow": [entry("rm -f x"), entry("echo a")]}});
    fs::write(p.file(), text.to_string()).unwrap();
    let (asked, _) = p.run("repo", &[bash("rm -f x"), bash("echo a")], ask_rule).await;
    assert_eq!(asked.len(), 2);
    // Plan refuses without asking; a deny rule too.
    let plan = |c: &mut RunConfig| c.mode = PermissionMode::Plan;
    let deny = |c: &mut RunConfig| {
        c.command_rules = CommandRules::new(&["echo".to_owned()], &[]).unwrap();
    };
    for (asked, log) in [
        p.run("repo", &[bash("echo a")], plan).await,
        p.run("repo", &[bash("echo a")], deny).await,
    ] {
        assert!(asked.is_empty());
        assert!(log.events().iter().any(|e| matches!(
            &e.payload,
            EventPayload::ToolResult { ok: false, .. }
        )));
    }
}

#[tokio::test]
async fn when_it_cannot_be_saved_the_command_runs_once_and_the_person_is_told() {
    let p = Place::new();
    let allowed = p.allowed(&p.path("repo"));
    fs::write(p.file(), "{ broken").unwrap();
    let (asked, log) = {
        // Loaded before the file broke, as in a session that is running.
        let home = p.path("home");
        fs::rename(p.file(), home.join("aside")).unwrap();
        let back = move |c: &mut RunConfig| {
            c.allowed = allowed;
            fs::rename(home.join("aside"), home.join(FILE)).unwrap();
        };
        p.run("repo", &[bash("echo a"), bash("echo a")], back).await
    };
    assert_eq!(asked.len(), 2, "not remembered, so asked again");
    assert_eq!(remembered(&log), [(ApprovalChoice::Allow, false); 2]);
    assert!(log.events().iter().any(|e| matches!(
        &e.payload,
        EventPayload::Error { message, .. } if message.contains("not saved")
    )));
    assert_eq!(fs::read_to_string(p.file()).unwrap(), "{ broken", "left alone");
}

#[test]
fn saving_keeps_the_other_settings_and_sessions_saving_together_lose_nothing() {
    let p = Place::new();
    let before = json!({"bash": {"deny": ["sudo"], "ask": ["git push"], "confine": {"network": true}}});
    fs::write(p.file(), before.to_string()).unwrap();
    std::thread::scope(|s| {
        for i in 0..8 {
            let p = &p;
            s.spawn(move || {
                let session = p.allowed(&p.path("repo")).unwrap();
                session.remember(&format!("echo {i}")).unwrap();
            });
        }
    });
    let mut saved = p.saved();
    saved.sort();
    assert_eq!(saved, (0..8).map(|i| format!("echo {i}")).collect::<Vec<_>>());
    let mut after: Value = serde_json::from_str(&fs::read_to_string(p.file()).unwrap()).unwrap();
    after["bash"].as_object_mut().unwrap().remove("allow");
    assert_eq!(after, before);
}

#[cfg(unix)]
#[test]
fn a_settings_file_that_is_a_link_stays_one() {
    let p = Place::new();
    let real = p.path("other/permissions.json");
    fs::write(&real, "{}").unwrap();
    std::os::unix::fs::symlink(&real, p.file()).unwrap();
    p.allowed(&p.path("repo")).unwrap().remember("echo a").unwrap();
    assert!(p.file().is_symlink());
    assert!(fs::read_to_string(&real).unwrap().contains("echo a"));
}
