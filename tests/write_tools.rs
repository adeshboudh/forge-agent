use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::Arc;

use forge::tools::edit_file::EditFile;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk};
use forge::tools::write_file::WriteFile;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
    fs::create_dir_all(dir.path().join(".forge-agent")).unwrap();
    fs::write(dir.path().join("a.txt"), "one\ntwo\ntwo\nthree\n").unwrap();
    fs::write(dir.path().join(".env"), "KEY=1\n").unwrap();
    dir
}

async fn call(tool: Arc<dyn Tool>, dir: &TempDir, args: Value, cancel: bool) -> ToolOutcome {
    let token = CancellationToken::new();
    if cancel {
        token.cancel();
    }
    let ctx = ToolContext {
        cwd: dir.path().into(),
        workspace_root: dir.path().into(),
        cancel: token,
        max_output_bytes: 20_000,
        call_id: "t".into(),
        artifacts_dir: None,
        mode: forge::security::permissions::PermissionMode::Work,
        write_lock: None,
        confine: None,
    };
    match tool.prepare(args) {
        Ok(invocation) => invocation.execute(ctx).await,
        Err(error) => ToolOutcome::fail(error),
    }
}

async fn edit(dir: &TempDir, path: &str, old: &str, new: &str) -> ToolOutcome {
    let args = json!({"path": path, "old_text": old, "new_text": new});
    call(Arc::new(EditFile), dir, args, false).await
}

#[cfg(unix)]
async fn write(dir: &TempDir, path: &str, content: &str) -> ToolOutcome {
    let args = json!({"path": path, "content": content});
    call(Arc::new(WriteFile), dir, args, false).await
}

fn read(dir: &TempDir, path: &str) -> String {
    fs::read_to_string(dir.path().join(path)).unwrap()
}

#[test]
fn both_declare_that_they_write() {
    let tools: [Arc<dyn Tool>; 2] = [Arc::new(EditFile), Arc::new(WriteFile)];
    for tool in tools {
        assert_eq!(tool.risk(), ToolRisk::WorkspaceWrite, "{}", tool.name());
    }
}

#[tokio::test]
async fn edit_replaces_a_unique_match() {
    let dir = fixture();
    let outcome = edit(&dir, "a.txt", "three", "3").await;
    assert!(outcome.ok, "{:?}", outcome.error);
    assert_eq!(read(&dir, "a.txt"), "one\ntwo\ntwo\n3\n");
}

#[tokio::test]
async fn an_edit_reports_where_it_landed_for_the_log() {
    let dir = fixture();
    let outcome = edit(&dir, "a.txt", "three", "3").await;
    let site = &outcome.metadata.as_ref().unwrap()["site"];
    assert_eq!(site["line"], 4);
    assert_eq!(site["before"], json!(["one", "two", "two"]));
    // Nothing below it, so the key is absent from the log, not an empty list.
    let typed: forge::agent::events::EditSite = serde_json::from_value(site.clone()).unwrap();
    assert!(typed.after.is_empty());
    assert!(!serde_json::to_string(&typed).unwrap().contains("after"));
    // A refused edit has no site.
    let refused = edit(&dir, "a.txt", "nowhere", "x").await;
    assert!(!refused.ok && refused.metadata.is_none());
}

#[tokio::test]
async fn edit_refuses_anything_ambiguous_and_leaves_the_file_alone() {
    let dir = fixture();
    for (old, new, needle) in [
        ("four", "4", "not found"),
        ("two", "2", "2 times"),
        ("", "x", "old_text"),
        ("one", "one", "identical"),
    ] {
        let outcome = edit(&dir, "a.txt", old, new).await;
        assert!(!outcome.ok, "{old:?}");
        let error = outcome.error.unwrap();
        assert!(error.contains(needle), "{old:?}: {error}");
    }
    assert_eq!(read(&dir, "a.txt"), "one\ntwo\ntwo\nthree\n");
}

#[tokio::test]
async fn edit_never_rewrites_a_file_it_cannot_round_trip() {
    let dir = fixture();
    fs::write(dir.path().join("latin1"), [b'a', 0xe9, b'\n']).unwrap();
    let outcome = edit(&dir, "latin1", "a", "b").await;
    assert!(outcome.error.unwrap().contains("UTF-8"));
    assert_eq!(
        fs::read(dir.path().join("latin1")).unwrap(),
        [b'a', 0xe9, b'\n']
    );
}

#[tokio::test]
async fn edit_explains_a_line_ending_mismatch() {
    let dir = fixture();
    fs::write(dir.path().join("dos.txt"), "a\r\nb\r\n").unwrap();
    let outcome = edit(&dir, "dos.txt", "a\nb", "c").await;
    assert!(outcome.error.unwrap().contains("CRLF"));
}

#[cfg(unix)]
#[tokio::test]
async fn write_creates_parents_and_replaces_keeping_permissions() {
    let dir = fixture();
    let created = write(&dir, "new/deep/file.sh", "echo 1\n").await;
    assert!(created.output.unwrap().starts_with("Created"));

    let path = dir.path().join("new/deep/file.sh");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let replaced = write(&dir, "new/deep/file.sh", "echo 2\n").await;
    assert!(replaced.output.unwrap().starts_with("Overwrote"));
    assert_eq!(read(&dir, "new/deep/file.sh"), "echo 2\n");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o755
    );
    // No temporary file is left behind.
    assert_eq!(
        fs::read_dir(dir.path().join("new/deep")).unwrap().count(),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn writes_cannot_reach_protected_places() {
    let dir = fixture();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path().join("planted"), dir.path().join("dangling")).unwrap();
    symlink(".git/hooks", dir.path().join("hooks")).unwrap();

    for path in [
        ".git/hooks/pre-commit",
        ".GIT/config",
        "hooks/pre-commit",
        ".forge-agent/config.json",
        ".agents/skills/plan/SKILL.md",
        ".AGENTS/Skills/new/SKILL.md",
        ".env",
        "../escape",
        "dangling",
    ] {
        let outcome = write(&dir, path, "x").await;
        assert!(!outcome.ok, "{path} was written");
    }
    assert!(!dir.path().join(".git/hooks/pre-commit").exists());
    assert!(!dir.path().join(".agents").exists());
    assert_eq!(read(&dir, ".env"), "KEY=1\n");
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

/// Only the skills folder is protected: `.agents/` also holds other tools' files.
#[tokio::test]
async fn the_rest_of_the_agents_folder_is_still_writable() {
    let dir = fixture();
    let outcome = write(&dir, ".agents/notes/x.md", "hello").await;
    assert!(outcome.ok, "{outcome:?}");
    assert_eq!(read(&dir, ".agents/notes/x.md"), "hello");
}

#[tokio::test]
async fn a_cancelled_call_changes_nothing() {
    let dir = fixture();
    let args = json!({"path": "a.txt", "content": "gone"});
    let outcome = call(Arc::new(WriteFile), &dir, args, true).await;
    assert!(!outcome.ok);
    assert_eq!(read(&dir, "a.txt"), "one\ntwo\ntwo\nthree\n");
}

/// The whole path: the model asks for an edit, the tool runs, and the logged
/// `tool.result` says where it landed. That is what the viewer reads.
#[tokio::test]
async fn the_logged_result_of_an_edit_says_where_it_landed() {
    use forge::agent::events::EventPayload;
    use forge::agent::runtime::{RunConfig, Runtime};
    use forge::providers::fake::{FakeProvider, calls_tool, says};
    use forge::security::permissions::PermissionMode;
    use forge::session::{EventLog, MemoryLog};
    use forge::tools::registry::ToolRegistry;

    let dir = fixture();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool(
            "edit_file",
            json!({"path": "a.txt", "old_text": "three", "new_text": "3"}),
        ),
        says("done"),
    ]));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(EditFile)).unwrap();
    let mut config = RunConfig::new("fake-1", dir.path().into());
    config.mode = PermissionMode::Full;
    let runtime = Runtime::new(provider, Arc::new(registry), config);
    let mut log = MemoryLog::default();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    runtime
        .run("edit it", &mut log, tx, CancellationToken::new())
        .await
        .unwrap();
    let site = log
        .events()
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::ToolResult { site, .. } => site.clone(),
            _ => None,
        })
        .expect("the result carries a site");
    assert_eq!(site.line, 4);
    assert_eq!(site.before, ["one", "two", "two"]);
}
