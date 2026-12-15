//! The old terminal layer (`tools::pty`, dead to the model since ticket #7)
//! as seen by a viewer and a typing person: polled reads through
//! `session::terminals` and shared writes. The model-facing `pty_*` tool
//! tests are gone with the tools; what remains covers the watch path the old
//! TUI still uses until ticket #13 deletes it.
//!
//! The `Rig` below still spawns terminals through the dead tool structs as
//! scaffolding. That is setup, not subject: nothing here asserts what the
//! model sees.

use std::sync::Arc;
use std::time::Duration;

use forge::tools::pty::{PtyStart, PtyWrite, Ptys};
use forge::tools::tool::{Tool, ToolContext, ToolOutcome};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct Rig {
    dir: TempDir,
    ptys: Arc<Ptys>,
}

impl Rig {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            ptys: Arc::new(Ptys::default()),
        }
    }

    fn ctx(&self, cancel: CancellationToken) -> ToolContext {
        ToolContext {
            cwd: self.dir.path().into(),
            workspace_root: self.dir.path().into(),
            cancel,
            max_output_bytes: 20_000,
            call_id: "c1".into(),
            artifacts_dir: None,
        }
    }

    async fn run(&self, tool: Arc<dyn Tool>, args: Value) -> ToolOutcome {
        self.run_with(tool, args, CancellationToken::new()).await
    }

    async fn run_with(
        &self,
        tool: Arc<dyn Tool>,
        args: Value,
        cancel: CancellationToken,
    ) -> ToolOutcome {
        match tool.prepare(args) {
            Ok(invocation) => invocation.execute(self.ctx(cancel)).await,
            Err(error) => ToolOutcome::fail(error),
        }
    }

    async fn start(&self, command: &str, wait_ms: u64) -> ToolOutcome {
        let tool = Arc::new(PtyStart::new(self.ptys.clone()));
        self.run(tool, json!({"command": command, "wait_ms": wait_ms}))
            .await
    }

    async fn write(&self, id: u32, text: &str, wait_ms: u64) -> ToolOutcome {
        let tool = Arc::new(PtyWrite::new(self.ptys.clone()));
        self.run(tool, json!({"id": id, "text": text, "wait_ms": wait_ms}))
            .await
    }
}

fn shown(outcome: &ToolOutcome) -> String {
    assert!(outcome.ok, "{outcome:?}");
    outcome.output.clone().unwrap()
}

/// The terminal's id, from `pty 3 · running`.
fn id_of(text: &str) -> u32 {
    let rest = text
        .strip_prefix("pty ")
        .unwrap_or_else(|| panic!("no header: {text}"));
    rest.split_whitespace().next().unwrap().parse().unwrap()
}

/// Wait for something that happens on another thread.
async fn eventually(mut done: impl FnMut() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never happened");
}

// --- what a viewer sees (docs/notes/pty-pane.md) -------------------------------

use forge::session::terminals::Terminals;

#[tokio::test]
async fn a_viewer_reads_a_terminal_without_taking_anything_from_the_model() {
    let rig = Rig::new();
    let first = shown(
        &rig.start("echo one; sleep 0.5; echo two; sleep 30", 300)
            .await,
    );
    let id = id_of(&first);

    let listed = rig.ptys.list();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].running && listed[0].command.starts_with("echo one"));

    // A viewer sees both lines once the second has been printed...
    let mut seen = String::new();
    eventually(|| {
        seen = rig.ptys.read(id, 0).unwrap().text;
        seen.contains("two")
    })
    .await;
    assert!(seen.contains("one") && seen.contains("two"), "{seen:?}");

    // ...a second viewer asking from the start sees the same...
    assert_eq!(rig.ptys.read(id, 0).unwrap().text, seen);
    // ...asking from where the first stopped sees nothing new...
    let read = rig.ptys.read(id, 0).unwrap();
    assert_eq!(rig.ptys.read(id, read.next).unwrap().text, "");

    // ...and the model still gets the line it had not read yet.
    let polled = shown(&rig.write(id, "", 1_000).await);
    assert!(polled.contains("two"), "{polled}");
}

#[tokio::test]
async fn a_finished_terminal_is_listed_as_exited_with_its_code() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("sleep 0.3; exit 3", 50).await));
    eventually(|| rig.ptys.read(id, 0).unwrap().exit == Some(3)).await;
    assert!(!rig.ptys.list()[0].running);
    assert!(!rig.ptys.read(id, 0).unwrap().running);
}

#[tokio::test]
async fn a_viewer_that_falls_behind_is_told_it_missed_something() {
    let rig = Rig::new();
    // About 100 KiB, past the 64 KiB a viewer can read back.
    let id = id_of(&shown(
        &rig.start("yes xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx | head -c 100000; echo the-end; sleep 30", 3_000)
            .await,
    ));
    let mut read = rig.ptys.read(id, 0).unwrap();
    eventually(|| {
        read = rig.ptys.read(id, 0).unwrap();
        read.text.contains("the-end")
    })
    .await;
    assert!(read.lost, "the start is gone");
    assert!(read.text.len() <= 65 * 1024);
    // Asking again from where it stopped is not "lost".
    assert!(!rig.ptys.read(id, read.next).unwrap().lost);
}

#[tokio::test]
async fn there_is_nothing_to_read_from_a_terminal_that_does_not_exist() {
    let rig = Rig::new();
    assert!(rig.ptys.read(9, 0).is_none());
    assert!(rig.ptys.list().is_empty());
}

// --- a person typing (docs/notes/pty-pane.md, step 2) ---------------------------

/// What a viewer has read of a terminal so far.
fn everything(rig: &Rig, id: u32) -> String {
    rig.ptys.read(id, 0).unwrap().text
}

#[tokio::test]
async fn what_a_person_types_reaches_the_program() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("cat", 200).await));
    let ptys = rig.ptys.clone();
    tokio::task::spawn_blocking(move || ptys.write(id, "hello from a person\n"))
        .await
        .unwrap()
        .unwrap();
    eventually(|| everything(&rig, id).contains("hello from a person")).await;
}

#[tokio::test]
async fn the_model_and_a_person_can_both_type_and_neither_line_is_torn() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("cat", 200).await));
    for i in 0..15 {
        let ptys = rig.ptys.clone();
        let person =
            tokio::task::spawn_blocking(move || ptys.write(id, &format!("HUMAN-LINE-{i}\n")));
        let said = format!("MODEL-LINE-{i}\n");
        let model = rig.write(id, &said, 30);
        let (person, model) = tokio::join!(person, model);
        person.unwrap().unwrap();
        assert!(model.ok);
    }
    eventually(|| everything(&rig, id).contains("HUMAN-LINE-14")).await;
    eventually(|| everything(&rig, id).contains("MODEL-LINE-14")).await;
    let seen = everything(&rig, id);
    for line in seen.lines() {
        assert!(
            !(line.contains("HUMAN") && line.contains("MODEL")),
            "a line was torn: {line:?}"
        );
    }
    for i in 0..15 {
        assert!(seen.contains(&format!("HUMAN-LINE-{i}")), "{i} is missing");
        assert!(seen.contains(&format!("MODEL-LINE-{i}")), "{i} is missing");
    }
}

#[tokio::test]
async fn typing_to_nothing_or_too_much_is_an_error_not_a_hang() {
    let rig = Rig::new();
    assert!(
        rig.ptys
            .write(9, "x")
            .unwrap_err()
            .contains("no terminal 9")
    );

    let id = id_of(&shown(&rig.start("sleep 0.3", 20).await));
    let too_long = "x".repeat(8_001);
    assert!(
        rig.ptys
            .write(id, &too_long)
            .unwrap_err()
            .contains("at most")
    );

    // Once the program has ended there is nobody to type to.
    eventually(|| !rig.ptys.read(id, 0).unwrap().running).await;
    assert!(rig.ptys.write(id, "hi\n").unwrap_err().contains("exited"));
}
