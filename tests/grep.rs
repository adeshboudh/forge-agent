use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::sync::Arc;

use forge::tools::grep::Grep;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, body) in [
        (
            "src/auth.rs",
            "fn login() {}\n// TODO token\nfn Logout() {}\n",
        ),
        ("src/main.rs", "fn main() { login(); }\n"),
        (".gitignore", "target/\n"),
        ("target/out.rs", "login\n"),
        (".env", "login=hunter2\n"),
        ("server.pem", "login\n"),
        (".ssh/config", "login\n"),
    ] {
        let full = dir.path().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, body).unwrap();
    }
    fs::write(dir.path().join("data.bin"), b"login\0\x01").unwrap();
    dir
}

async fn grep_with(dir: &TempDir, args: Value, max_output_bytes: usize) -> ToolOutcome {
    let tool: Arc<dyn Tool> = Arc::new(Grep);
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

async fn grep(dir: &TempDir, args: Value) -> String {
    let outcome = grep_with(dir, args.clone(), 20_000).await;
    assert!(outcome.ok, "{args}: {:?}", outcome.error);
    outcome.output.unwrap()
}

#[test]
fn is_read_only() {
    let tool: Arc<dyn Tool> = Arc::new(Grep);
    assert_eq!(tool.risk(), ToolRisk::ReadOnly);
}

#[tokio::test]
async fn reports_path_line_and_text_and_skips_what_it_must() {
    let dir = fixture();
    // No ignored, secret, private or binary files.
    assert_eq!(
        grep(&dir, json!({"pattern": "login"})).await,
        "src/auth.rs:1: fn login() {}\nsrc/main.rs:1: fn main() { login(); }"
    );
}

#[tokio::test]
async fn supports_regex_case_and_glob() {
    let dir = fixture();
    assert_eq!(
        grep(&dir, json!({"pattern": "fn logout"})).await,
        "No matches for fn logout"
    );
    assert_eq!(
        grep(&dir, json!({"pattern": "fn logout", "ignore_case": true})).await,
        "src/auth.rs:3: fn Logout() {}"
    );
    assert_eq!(
        grep(&dir, json!({"pattern": "login", "glob": "main.*"})).await,
        "src/main.rs:1: fn main() { login(); }"
    );
}

#[tokio::test]
async fn searches_one_file_or_one_directory() {
    let dir = fixture();
    for path in ["src/auth.rs", "src"] {
        let output = grep(&dir, json!({"pattern": "TODO", "path": path})).await;
        assert_eq!(output, "src/auth.rs:2: // TODO token", "{path}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_cannot_reach_a_secret_or_leave_the_workspace() {
    let dir = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("o.txt"), "login\n").unwrap();
    symlink(".env", dir.path().join("src/settings")).unwrap();
    symlink(outside.path(), dir.path().join("src/away")).unwrap();

    let output = grep(&dir, json!({"pattern": "login", "path": "src"})).await;
    assert!(
        !output.contains("hunter2") && !output.contains("o.txt"),
        "{output}"
    );
    for path in [".env", "src/settings", "src/away"] {
        let outcome = grep_with(&dir, json!({"pattern": "login", "path": path}), 20_000).await;
        assert!(!outcome.ok, "{path}");
    }
}

#[tokio::test]
async fn long_lines_and_many_matches_are_bounded() {
    let dir = fixture();
    let long = format!("{}needle\n", "é".repeat(2_000));
    fs::write(dir.path().join("long.txt"), long).unwrap();
    let output = grep(&dir, json!({"pattern": "needle"})).await;
    assert!(output.len() < 1_200, "{}", output.len());
    assert!(output.ends_with('…'), "{output}");

    fs::write(dir.path().join("many.txt"), "hit\n".repeat(250)).unwrap();
    let outcome = grep_with(&dir, json!({"pattern": "hit"}), 20_000).await;
    let output = outcome.output.unwrap();
    assert!(output.starts_with("many.txt:1: hit\nmany.txt:2: hit\n"));
    assert!(output.contains("[showing 100 of 250 matches]"));
    assert_eq!(outcome.metadata.unwrap()["truncated"], true);
}

#[tokio::test]
async fn oversized_files_are_skipped_and_reported() {
    let dir = fixture();
    fs::write(dir.path().join("huge.log"), "x\n".repeat(3_000_000)).unwrap();
    let output = grep(&dir, json!({"pattern": "login"})).await;
    assert!(output.contains("[skipped 1 file over 5 MB]"), "{output}");
}

#[tokio::test]
async fn failures_are_data_with_a_useful_message() {
    let dir = fixture();
    for (args, needle) in [
        (json!({"pattern": ""}), "pattern"),
        (json!({"pattern": "("}), "invalid pattern"),
        (json!({"pattern": "a", "glob": "["}), "invalid glob"),
        (json!({"pattern": "a", "path": "nope"}), "not found"),
        (
            json!({"pattern": "a", "path": ".."}),
            "escapes the workspace",
        ),
    ] {
        let outcome = grep_with(&dir, args.clone(), 20_000).await;
        assert!(!outcome.ok, "{args}");
        let error = outcome.error.unwrap();
        assert!(error.contains(needle), "{args}: {error}");
    }
}
