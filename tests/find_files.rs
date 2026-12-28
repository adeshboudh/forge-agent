use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::sync::Arc;

use forge::tools::find_files::FindFiles;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, body) in [
        ("Cargo.toml", ""),
        ("src/main.rs", ""),
        ("src/tools/grep.rs", ""),
        (".github/ci.yml", ""),
        (".gitignore", "target/\n*.log\n"),
        ("target/debug/build.rs", ""),
        ("run.log", ""),
        (".git/hooks/x.rs", ""),
        (".ssh/key.rs", ""),
        (".env", ""),
    ] {
        let full = dir.path().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, body).unwrap();
    }
    dir
}

async fn find_with(dir: &TempDir, args: Value, max_output_bytes: usize) -> ToolOutcome {
    let tool: Arc<dyn Tool> = Arc::new(FindFiles);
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

async fn find(dir: &TempDir, args: Value) -> String {
    let outcome = find_with(dir, args.clone(), 20_000).await;
    assert!(outcome.ok, "{args}: {:?}", outcome.error);
    outcome.output.unwrap()
}

#[test]
fn is_read_only() {
    let tool: Arc<dyn Tool> = Arc::new(FindFiles);
    assert_eq!(tool.risk(), ToolRisk::ReadOnly);
}

#[tokio::test]
async fn a_bare_pattern_matches_names_at_any_depth() {
    let dir = fixture();
    // Not target/ (ignored), not .git/, not .ssh/.
    assert_eq!(
        find(&dir, json!({"pattern": "*.rs"})).await,
        "src/main.rs\nsrc/tools/grep.rs"
    );
}

#[tokio::test]
async fn a_pattern_with_a_slash_matches_the_relative_path() {
    let dir = fixture();
    assert_eq!(
        find(&dir, json!({"pattern": "src/*.rs"})).await,
        "src/main.rs"
    );
    assert_eq!(
        find(&dir, json!({"pattern": "src/**/*.rs"})).await,
        "src/main.rs\nsrc/tools/grep.rs"
    );
}

#[tokio::test]
async fn searching_a_subdirectory_still_returns_workspace_paths() {
    let dir = fixture();
    // The result must be usable as a read_file argument.
    assert_eq!(
        find(&dir, json!({"pattern": "*.rs", "path": "src/tools"})).await,
        "src/tools/grep.rs"
    );
    assert_eq!(
        find(&dir, json!({"pattern": "tools/*.rs", "path": "src"})).await,
        "src/tools/grep.rs"
    );
}

#[tokio::test]
async fn dotfiles_are_found_and_ignored_files_are_not() {
    let dir = fixture();
    assert_eq!(
        find(&dir, json!({"pattern": "*.yml"})).await,
        ".github/ci.yml"
    );
    assert_eq!(find(&dir, json!({"pattern": ".env"})).await, ".env");
    assert!(
        find(&dir, json!({"pattern": "*.log"}))
            .await
            .starts_with("No files match")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_are_not_followed() {
    let dir = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.rs"), "").unwrap();
    symlink(outside.path(), dir.path().join("src/away")).unwrap();
    assert!(
        !find(&dir, json!({"pattern": "*.rs"}))
            .await
            .contains("secret")
    );
}

#[tokio::test]
async fn many_matches_are_capped_in_path_order() {
    let dir = fixture();
    for i in 0..600 {
        fs::write(dir.path().join(format!("src/f{i:04}.txt")), "").unwrap();
    }
    let output = find(&dir, json!({"pattern": "*.txt"})).await;
    assert!(output.starts_with("src/f0000.txt\nsrc/f0001.txt\n"));
    assert!(output.contains("src/f0499.txt\n\n[showing 500 of 600 files]"));
}

#[tokio::test]
async fn failures_are_data_with_a_useful_message() {
    let dir = fixture();
    for (args, needle) in [
        (json!({"pattern": ""}), "pattern"),
        (json!({"pattern": "a["}), "invalid pattern"),
        (
            json!({"pattern": "*", "path": "Cargo.toml"}),
            "not a directory",
        ),
        (json!({"pattern": "*", "path": "nope"}), "not found"),
        (
            json!({"pattern": "*", "path": ".."}),
            "escapes the workspace",
        ),
        (json!({}), "Invalid arguments"),
    ] {
        let outcome = find_with(&dir, args.clone(), 20_000).await;
        assert!(!outcome.ok, "{args}");
        let error = outcome.error.unwrap();
        assert!(error.contains(needle), "{args}: {error}");
    }
}
