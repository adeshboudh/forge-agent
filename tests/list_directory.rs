use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::sync::Arc;

use forge::tools::list_directory::ListDirectory;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::create_dir(root.join(".ssh")).unwrap();
    fs::write(root.join("Cargo.toml"), "x").unwrap();
    fs::write(root.join("apple.txt"), "x").unwrap();
    fs::write(root.join(".env"), "KEY=1").unwrap();
    dir
}

async fn list_with(dir: &TempDir, args: Value, max_output_bytes: usize) -> ToolOutcome {
    let tool: Arc<dyn Tool> = Arc::new(ListDirectory);
    let ctx = ToolContext {
        cwd: dir.path().into(),
        workspace_root: dir.path().into(),
        cancel: CancellationToken::new(),
        max_output_bytes,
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

async fn list(dir: &TempDir, args: Value) -> ToolOutcome {
    list_with(dir, args, 20_000).await
}

#[test]
fn is_read_only_and_needs_no_arguments() {
    let tool: Arc<dyn Tool> = Arc::new(ListDirectory);
    assert_eq!(tool.risk(), ToolRisk::ReadOnly);
    assert!(tool.parameters().get("required").is_none());
}

#[tokio::test]
async fn lists_the_root_sorted_with_dotfiles_and_dir_marks() {
    let dir = fixture();
    let outcome = list(&dir, json!({})).await;
    assert_eq!(
        outcome.output.as_deref(),
        Some(".env\n.ssh/\napple.txt\nCargo.toml\nsrc/")
    );
    assert_eq!(outcome.metadata.unwrap()["totalEntries"], 5);
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_are_marked_and_not_followed() {
    let dir = fixture();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), dir.path().join("src/away")).unwrap();
    let outcome = list(&dir, json!({"path": "src"})).await;
    assert_eq!(outcome.output.as_deref(), Some("away@"));
    assert!(!list(&dir, json!({"path": "src/away"})).await.ok);
}

// Windows file names cannot contain a newline, so the case cannot arise there.
#[cfg(unix)]
#[tokio::test]
async fn a_newline_in_a_name_cannot_fake_an_entry() {
    let dir = fixture();
    fs::write(dir.path().join("src/a\nb"), "x").unwrap();
    let outcome = list(&dir, json!({"path": "src"})).await;
    assert_eq!(outcome.output.as_deref(), Some("a\\nb"));
}

#[tokio::test]
async fn an_empty_directory_says_so() {
    let dir = fixture();
    let outcome = list(&dir, json!({"path": "src"})).await;
    assert_eq!(outcome.output.as_deref(), Some("(empty directory)"));
}

#[tokio::test]
async fn large_directories_are_capped_and_say_so() {
    let dir = fixture();
    for i in 0..600 {
        fs::write(dir.path().join(format!("src/f{i:04}")), "").unwrap();
    }
    let outcome = list(&dir, json!({"path": "src"})).await;
    let output = outcome.output.unwrap();
    assert!(output.starts_with("f0000\nf0001\n"), "{output}");
    assert!(output.contains("f0499\n\n[showing 500 of 600 entries]"));
    assert_eq!(outcome.metadata.unwrap()["truncated"], true);
}

#[tokio::test]
async fn the_byte_limit_cuts_between_entries() {
    let dir = fixture();
    let outcome = list_with(&dir, json!({}), 12).await;
    assert_eq!(
        outcome.output.as_deref(),
        Some(".env\n.ssh/\n\n[showing 2 of 5 entries]")
    );
}

#[tokio::test]
async fn failures_are_data_with_a_useful_message() {
    let dir = fixture();
    for (path, needle) in [
        ("apple.txt", "read_file"),
        ("nope", "not found"),
        ("..", "escapes the workspace"),
        (".ssh", "secrets"),
    ] {
        let outcome = list(&dir, json!({ "path": path })).await;
        assert!(!outcome.ok, "{path}");
        let error = outcome.error.unwrap();
        assert!(error.contains(needle), "{path}: {error}");
    }
}

/// Seen in a live run: models send "" to mean "the root".
#[tokio::test]
async fn an_empty_path_means_the_root() {
    let dir = fixture();
    let outcome = list(&dir, json!({"path": ""})).await;
    assert_eq!(outcome.output, list(&dir, json!({})).await.output);
}
