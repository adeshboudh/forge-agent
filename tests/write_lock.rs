//! The path lock (src/security/lock.rs): which files a worker may change.
//! The names a test uses here are the ones the code must provide.

use std::fs;
use std::sync::Arc;

use forge::security::lock::WriteLock;
use forge::security::permissions::PermissionMode;
use forge::tools::edit_file::EditFile;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome};
use forge::tools::write_file::WriteFile;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|i| (*i).to_owned()).collect()
}

fn workspace() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src/deep")).unwrap();
    fs::create_dir_all(dir.path().join("tests")).unwrap();
    fs::write(dir.path().join("src/lib.rs"), "fn a() {}\n").unwrap();
    fs::write(dir.path().join("tests/t.rs"), "fn t() {}\n").unwrap();
    dir
}

async fn call(
    tool: Arc<dyn Tool>,
    dir: &TempDir,
    lock: Option<WriteLock>,
    args: Value,
) -> ToolOutcome {
    let ctx = ToolContext {
        cwd: dir.path().into(),
        workspace_root: dir.path().into(),
        cancel: CancellationToken::new(),
        max_output_bytes: 20_000,
        call_id: "t".into(),
        artifacts_dir: None,
        mode: PermissionMode::Work,
        write_lock: lock.map(Arc::new),
        confine: None,
    };
    match tool.prepare(args) {
        Ok(invocation) => invocation.execute(ctx).await,
        Err(error) => ToolOutcome::fail(error),
    }
}

fn lock(dir: &TempDir, files: &[&str], locked: &[&str]) -> WriteLock {
    WriteLock::new(dir.path(), &s(files), &s(locked)).unwrap()
}

#[test]
fn a_file_or_a_folder_in_the_list_is_allowed_and_nothing_else_is() {
    let dir = workspace();
    let lock = lock(&dir, &["src/lib.rs", "tests/new"], &[]);
    assert!(lock.check(std::path::Path::new("src/lib.rs")).is_ok());
    assert!(
        lock.check(std::path::Path::new("tests/new/a.rs")).is_ok(),
        "inside a listed folder"
    );
    let err = lock
        .check(std::path::Path::new("src/other.rs"))
        .unwrap_err();
    assert!(
        err.contains("src/other.rs") && err.contains("ask_manager"),
        "{err}"
    );
    // A name that only starts the same is not inside it.
    assert!(lock.check(std::path::Path::new("src/lib.rs.bak")).is_err());
    assert!(
        lock.check(std::path::Path::new("tests/newer/a.rs"))
            .is_err()
    );
}

#[test]
fn a_locked_path_wins_over_an_allowed_folder() {
    let dir = workspace();
    // The test lives inside the folder the worker may change.
    let lock = lock(&dir, &["src"], &["src/lib.rs"]);
    assert!(lock.check(std::path::Path::new("src/deep/x.rs")).is_ok());
    let err = lock.check(std::path::Path::new("src/lib.rs")).unwrap_err();
    assert!(
        err.contains("locked") && err.contains("src/lib.rs"),
        "{err}"
    );
}

#[test]
fn only_locked_paths_means_everything_else_is_open() {
    let dir = workspace();
    let lock = lock(&dir, &[], &["tests"]);
    assert!(lock.check(std::path::Path::new("src/lib.rs")).is_ok());
    assert!(lock.check(std::path::Path::new("tests/t.rs")).is_err());
}

#[test]
fn a_list_that_leaves_the_workspace_or_names_a_protected_folder_is_refused_when_made() {
    let dir = workspace();
    for bad in [
        "../outside",
        "/etc/passwd",
        ".git/hooks/pre-commit",
        ".forge-agent/x",
        "",
    ] {
        assert!(
            WriteLock::new(dir.path(), &s(&[bad]), &[]).is_err(),
            "files: {bad:?}"
        );
    }
    assert!(WriteLock::new(dir.path(), &[], &s(&["../outside"])).is_err());
    let many: Vec<String> = (0..60).map(|i| format!("f{i}")).collect();
    assert!(
        WriteLock::new(dir.path(), &many, &[]).is_err(),
        "a list this long is not a scope"
    );
}

#[test]
fn dots_in_a_requested_path_cannot_step_out_of_the_list() {
    let dir = workspace();
    let lock = lock(&dir, &["src"], &["src/lib.rs"]);
    // Resolved before it is compared: these are all src/lib.rs.
    for path in ["src/./lib.rs", "src/deep/../lib.rs", "tests/../src/lib.rs"] {
        let resolved = forge::security::paths::resolve_for_write(path, dir.path()).unwrap();
        assert!(lock.check(&resolved.relative).is_err(), "{path}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_inside_an_allowed_folder_cannot_reach_a_locked_file() {
    let dir = workspace();
    std::os::unix::fs::symlink(
        dir.path().join("tests/t.rs"),
        dir.path().join("src/alias.rs"),
    )
    .unwrap();
    let l = lock(&dir, &["src"], &["tests"]);
    let out = call(
        Arc::new(WriteFile),
        &dir,
        Some(l),
        json!({"path": "src/alias.rs", "content": "x"}),
    )
    .await;
    assert!(!out.ok, "the link leads to a locked file");
    assert_eq!(
        fs::read_to_string(dir.path().join("tests/t.rs")).unwrap(),
        "fn t() {}\n"
    );
}

#[tokio::test]
async fn write_and_edit_obey_the_lock_and_leave_the_file_alone_when_refused() {
    let dir = workspace();
    let l = || Some(lock(&dir, &["src"], &["src/lib.rs"]));
    // Outside the list: refused, not created.
    let out = call(
        Arc::new(WriteFile),
        &dir,
        l(),
        json!({"path": "tests/new.rs", "content": "x"}),
    )
    .await;
    assert!(
        !out.ok && out.error.as_deref().unwrap().contains("ask_manager"),
        "{out:?}"
    );
    assert!(!dir.path().join("tests/new.rs").exists());
    // Locked, though inside the allowed folder: neither tool changes it.
    let out = call(
        Arc::new(WriteFile),
        &dir,
        l(),
        json!({"path": "src/lib.rs", "content": "x"}),
    )
    .await;
    assert!(!out.ok, "{out:?}");
    let out = call(
        Arc::new(EditFile),
        &dir,
        l(),
        json!({"path": "src/lib.rs", "old_text": "fn a", "new_text": "fn b"}),
    )
    .await;
    assert!(!out.ok, "{out:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("src/lib.rs")).unwrap(),
        "fn a() {}\n"
    );
    // Inside and not locked: works.
    let out = call(
        Arc::new(WriteFile),
        &dir,
        l(),
        json!({"path": "src/deep/ok.rs", "content": "y"}),
    )
    .await;
    assert!(out.ok, "{out:?}");
}

#[tokio::test]
async fn without_a_lock_nothing_changes() {
    let dir = workspace();
    let out = call(
        Arc::new(WriteFile),
        &dir,
        None,
        json!({"path": "tests/free.rs", "content": "x"}),
    )
    .await;
    assert!(out.ok, "{out:?}");
}
