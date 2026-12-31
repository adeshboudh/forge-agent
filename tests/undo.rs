//! `forge undo`: real runs that change a real folder, then the real binary.

#[cfg(unix)]
#[allow(dead_code, reason = "this test does not use the mock model server")]
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, MutexGuard};

use forge::agent::context::build_messages;
use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::platform::plain;
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::providers::provider::ModelMessage;
use forge::security::permissions::PermissionMode;
use forge::session::store::{JsonlSession, log_path, read_events};
use forge::tools::bash::Bash;
use forge::tools::registry::ToolRegistry;
use forge::undo::Snapshots;
use serde_json::json;
use tempfile::TempDir;

/// One test at a time. A test that starts a program copies, for a moment, every
/// open file of this process, the session lock of another test included, and
/// that session then looks as if it were running.
static ONE: Mutex<()> = Mutex::new(());

struct Place {
    root: TempDir,
    _alone: MutexGuard<'static, ()>,
}

impl Place {
    fn new() -> Self {
        let alone = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("home")).unwrap();
        fs::create_dir_all(root.path().join("repo/src")).unwrap();
        let place = Self {
            root,
            _alone: alone,
        };
        place.write("src/a.txt", "one\r\ntwo\n");
        place.write("keep.txt", "keep");
        place
    }

    fn home(&self) -> PathBuf {
        plain(&self.root.path().canonicalize().unwrap()).join("home")
    }

    fn repo(&self) -> PathBuf {
        plain(&self.root.path().canonicalize().unwrap()).join("repo")
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.repo().join(name), text).unwrap();
    }

    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.repo().join(name)).ok()
    }

    fn sessions(&self) -> PathBuf {
        self.home().join(".forge-agent/sessions")
    }

    /// One run of session `s1` in which the model runs `command`.
    async fn run(&self, command: &str) {
        let dir = self.sessions();
        let mut log = JsonlSession::open(&dir, "s1")
            .or_else(|_| JsonlSession::create(&dir, "s1"))
            .unwrap();
        let mut registry = ToolRegistry::default();
        registry.register(Arc::new(Bash)).unwrap();
        // As the binary has it: on Windows this starts with `\\?\`.
        let workspace = self.repo().canonicalize().unwrap();
        let mut config = RunConfig::new("fake", workspace.clone());
        config.mode = PermissionMode::Bypass;
        let snapshots = Snapshots::new(&self.home(), &workspace, "s1").unwrap();
        config.snapshots = Some(Arc::new(snapshots));
        let turns = vec![
            calls_tool("bash", json!({"command": command})),
            says("done"),
        ];
        let (sender, _) = tokio::sync::mpsc::channel(1);
        Runtime::new(
            Arc::new(FakeProvider::new(turns)),
            Arc::new(registry),
            config,
        )
        .run("go", &mut log, sender, Default::default())
        .await
        .unwrap();
    }

    fn undo(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_forge"))
            .arg("undo")
            .args(args)
            .env("HOME", self.home())
            .current_dir(self.repo())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    /// Undo that has to work. Returns what it said.
    fn undone(&self) -> String {
        let output = self.undo(&["--yes"]);
        assert!(output.status.success(), "{}", all(&output));
        all(&output)
    }
}

fn all(output: &Output) -> String {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    text(&output.stdout) + &text(&output.stderr)
}

#[tokio::test]
async fn what_a_command_changed_deleted_and_made_is_taken_back() {
    let p = Place::new();
    // As a pattern the first name would match the second, not itself.
    p.write("we[i]rd x.txt", "star");
    p.write("weird x.txt", "plain");
    p.run(
        "echo bad > src/a.txt; rm keep.txt 'we[i]rd x.txt'; mkdir -p new/deep; echo x > new/deep/f",
    )
    .await;
    assert!(p.read("keep.txt").is_none(), "control: it did the harm");
    p.write("weird x.txt", "mine, written after the run");

    let said = p.undone();
    assert_eq!(
        p.read("src/a.txt").unwrap(),
        "one\r\ntwo\n",
        "byte for byte"
    );
    assert_eq!(p.read("keep.txt").unwrap(), "keep");
    assert_eq!(p.read("we[i]rd x.txt").unwrap(), "star");
    assert!(!p.repo().join("new").exists(), "with the folders it made");
    assert_eq!(p.read("weird x.txt").unwrap(), "mine, written after the run");
    assert!(said.contains("3 put back, 1 deleted"), "{said}");

    // The order in the log: stored before the change, and again at the end.
    let events = read_events(&log_path(&p.sessions(), "s1")).unwrap();
    let shape: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::WorkspaceSnapshot { end, .. } => Some(format!("stored end={end}")),
            EventPayload::ToolResult { .. } => Some("result".into()),
            EventPayload::RunEnd { .. } => Some("end".into()),
            EventPayload::WorkspaceUndo { .. } => Some("undo".into()),
            _ => None,
        })
        .collect();
    assert_eq!(
        shape,
        [
            "stored end=false",
            "result",
            "stored end=true",
            "end",
            "undo"
        ]
    );
    let told = build_messages(&events).into_iter().any(|m| {
        matches!(m, ModelMessage::User { content }
            if content.contains("undid") && content.contains("keep.txt"))
    });
    assert!(told, "the model must not go on from files that are gone");
}

#[tokio::test]
async fn a_file_changed_since_the_run_is_left_alone() {
    let p = Place::new();
    p.run("echo bad > src/a.txt; echo x > made; rm keep.txt")
        .await;
    p.write("src/a.txt", "my own fix");
    p.write("made", "my own text");
    let said = p.undone();
    assert_eq!(p.read("src/a.txt").unwrap(), "my own fix");
    assert_eq!(p.read("made").unwrap(), "my own text");
    assert_eq!(p.read("keep.txt").unwrap(), "keep");
    assert_eq!(said.matches("changed after the run").count(), 2, "{said}");
}

#[tokio::test]
async fn undo_goes_back_run_by_run() {
    let p = Place::new();
    p.run("echo first > keep.txt").await;
    p.run("true").await;
    p.run("echo third > keep.txt").await;
    p.undone();
    assert_eq!(p.read("keep.txt").unwrap(), "first\n");
    p.undone(); // the run that changed nothing
    p.undone();
    assert_eq!(p.read("keep.txt").unwrap(), "keep");
    let nothing = p.undo(&["--yes"]);
    assert!(!nothing.status.success() && all(&nothing).contains("anything to undo"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_left_by_the_run_does_not_lead_the_undo_outside() {
    let p = Place::new();
    let outside = p.home().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("a.txt"), "not yours").unwrap();
    let link = format!("rm -r src; ln -s {} src", outside.display());
    p.run(&link).await;
    p.undone();
    assert_eq!(
        fs::read_to_string(outside.join("a.txt")).unwrap(),
        "not yours"
    );
    assert!(p.repo().join("src").symlink_metadata().unwrap().is_dir());
    assert_eq!(p.read("src/a.txt").unwrap(), "one\r\ntwo\n");

    // And one put there after the run, which undo then has to keep.
    p.run("rm src/a.txt; touch src/new").await;
    fs::remove_dir_all(p.repo().join("src")).unwrap();
    std::os::unix::fs::symlink(&outside, p.repo().join("src")).unwrap();
    fs::write(outside.join("new"), "not yours").unwrap();
    fs::remove_file(outside.join("a.txt")).unwrap();
    p.undone();
    assert!(!outside.join("a.txt").exists() && outside.join("new").exists());
    let link = p.repo().join("src").symlink_metadata().unwrap();
    assert!(link.is_symlink(), "the person's own link stays");
}

#[tokio::test]
async fn the_persons_git_and_ignored_files_are_not_touched() {
    let p = Place::new();
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .args(args)
            .current_dir(p.repo())
            .output();
        assert!(done.unwrap().status.success(), "{args:?}");
    };
    git(&["init", "-q"]);
    // Would run a program, and change every byte, if git obeyed it.
    git(&["config", "filter.x.clean", "touch ../filter-ran; cat"]);
    p.write(".gitattributes", "* filter=x text eol=lf\n");
    p.write(".gitignore", "secret\n");
    p.write("secret", "s");
    let index = || fs::read(p.repo().join(".git/config")).unwrap();
    let before = index();
    p.run("rm secret src/a.txt; echo x > keep.txt").await;
    p.undone();
    assert_eq!(p.read("keep.txt").unwrap(), "keep");
    assert_eq!(p.read("src/a.txt").unwrap(), "one\r\ntwo\n", "not eol=lf");
    assert!(p.read("secret").is_none(), "a documented limit");
    assert_eq!(index(), before);
    assert!(!p.repo().join(".git/index").exists(), "nothing was staged");
    assert!(!p.repo().parent().unwrap().join("filter-ran").exists());
}

#[tokio::test]
async fn nothing_happens_without_a_yes_or_while_the_session_runs() {
    let p = Place::new();
    p.run("echo bad > keep.txt").await;
    let unasked = p.undo(&[]);
    assert!(!unasked.status.success());
    assert!(all(&unasked).contains("put back keep.txt") && all(&unasked).contains("--yes"));
    assert_eq!(p.read("keep.txt").unwrap(), "bad\n");

    let running = JsonlSession::open(&p.sessions(), "s1").unwrap();
    assert!(!p.undo(&["s1", "--yes"]).status.success());
    assert_eq!(p.read("keep.txt").unwrap(), "bad\n");
    drop(running);
    p.undone();
    assert_eq!(p.read("keep.txt").unwrap(), "keep");
}

#[tokio::test]
async fn a_run_that_was_killed_can_be_undone() {
    let p = Place::new();
    p.run("echo bad > keep.txt").await;
    let path = log_path(&p.sessions(), "s1");
    let log = fs::read_to_string(&path).unwrap();
    let cut: Vec<&str> = log
        .lines()
        .take_while(|l| !l.contains("\"end\":true"))
        .collect();
    fs::write(&path, cut.join("\n") + "\n").unwrap();
    p.undone();
    assert_eq!(p.read("keep.txt").unwrap(), "keep");
}

#[tokio::test]
async fn no_snapshot_means_a_notice_and_the_run_goes_on() {
    let p = Place::new();
    // A repository without a commit: git cannot store it.
    fs::create_dir(p.repo().join("inner")).unwrap();
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(p.repo().join("inner"))
        .status();
    assert!(init.unwrap().success());
    p.run("echo done > keep.txt").await;
    assert_eq!(p.read("keep.txt").unwrap(), "done\n");
    let events = read_events(&log_path(&p.sessions(), "s1")).unwrap();
    let notices = events
        .iter()
        .filter(|e| {
            matches!(&e.payload, EventPayload::Error { message, recoverable: true, .. }
                if message.contains("no undo for this run"))
        })
        .count();
    assert_eq!(notices, 1);
}

#[test]
fn the_home_folder_is_not_stored() {
    let p = Place::new();
    for workspace in [p.home(), p.root.path().to_owned()] {
        assert!(Snapshots::new(&p.home(), &workspace, "s").is_err());
    }
    assert!(Snapshots::new(&p.home(), Path::new(&p.repo()), "s").is_ok());
}

/// The same thing typed into the real terminal interface.
#[cfg(unix)]
#[tokio::test]
async fn slash_undo_in_the_real_terminal_interface() {
    let p = Place::new();
    p.run("echo bad > keep.txt; echo x > junk").await;
    let mut tty = support::tty::Tty::forge(&p.home(), &[], &["tui", "--session", "s1"]);
    tty.wait_after(0, "done").await;
    let before = tty.screen().len();
    tty.send(b"/undo\r");
    tty.wait_after(before, "junk").await;
    assert_eq!(p.read("keep.txt").unwrap(), "bad\n", "only asked so far");
    let before = tty.screen().len();
    tty.send(b"y");
    tty.wait_after(before, "undone").await;
    assert_eq!(p.read("keep.txt").unwrap(), "keep");
    assert!(p.read("junk").is_none());
}
