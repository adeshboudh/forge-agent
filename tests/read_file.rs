use std::fs;
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

use forge::tools::read_file::ReadFile;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/app.ts"), "one\ntwo\nthree\n").unwrap();
    fs::write(root.join("empty.txt"), "").unwrap();
    fs::write(root.join("no-trailing.txt"), "a\nb").unwrap();
    fs::write(root.join("binary.bin"), [0x89, 0x50, 0x00, 0x01]).unwrap();
    fs::write(root.join("latin1.txt"), [b'c', b'a', b'f', 0xe9, b'\n']).unwrap();
    let long: String = (1..=1200).map(|i| format!("line {i}\n")).collect();
    fs::write(root.join("long.txt"), long).unwrap();
    dir
}

async fn read_with(dir: &TempDir, args: Value, max_output_bytes: usize) -> ToolOutcome {
    let tool: Arc<dyn Tool> = Arc::new(ReadFile);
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

async fn read(dir: &TempDir, args: Value) -> ToolOutcome {
    read_with(dir, args, 20_000).await
}

fn meta(outcome: &ToolOutcome, key: &str) -> Value {
    outcome.metadata.as_ref().unwrap()[key].clone()
}

#[tokio::test]
async fn reads_with_1_based_line_numbers() {
    let dir = fixture();
    let outcome = read(&dir, json!({"path": "src/app.ts"})).await;
    assert_eq!(outcome.output.as_deref(), Some("1\tone\n2\ttwo\n3\tthree"));
    assert_eq!(meta(&outcome, "totalLines"), 3);
}

#[tokio::test]
async fn a_trailing_newline_adds_no_phantom_line() {
    let dir = fixture();
    let outcome = read(&dir, json!({"path": "no-trailing.txt"})).await;
    assert_eq!(meta(&outcome, "totalLines"), 2);
    assert_eq!(outcome.output.as_deref(), Some("1\ta\n2\tb"));
}

#[tokio::test]
async fn offset_and_limit_page_through_a_file() {
    let dir = fixture();
    let outcome = read(&dir, json!({"path": "src/app.ts", "offset": 2, "limit": 1})).await;
    let output = outcome.output.clone().unwrap();
    assert!(output.starts_with("2\ttwo"));
    assert!(output.contains("showing lines 2-2 of 3; read again with offset 3"));
    assert_eq!(meta(&outcome, "shownLines"), 1);
}

#[tokio::test]
async fn the_default_window_is_500_lines() {
    let dir = fixture();
    let outcome = read(&dir, json!({"path": "long.txt"})).await;
    assert_eq!(meta(&outcome, "shownLines"), 500);
    let output = outcome.output.unwrap();
    assert!(output.contains("showing lines 1-500 of 1200"));
    assert!(output.contains("offset 501"));
}

#[tokio::test]
async fn byte_truncation_reports_only_lines_actually_shown() {
    let dir = fixture();
    let outcome = read_with(&dir, json!({"path": "long.txt"}), 200).await;
    let output = outcome.output.clone().unwrap();
    assert_eq!(meta(&outcome, "truncated"), true);
    assert!(output.contains("bytes exceeded the 200 byte limit]"));

    // The continuation must start right after the last line the model saw.
    let shown = meta(&outcome, "shownLines").as_u64().unwrap();
    assert!(shown > 0 && shown < 500);
    assert!(output.contains(&format!("\tline {shown}\n")));
    assert!(!output.contains(&format!("\tline {}", shown + 1)));
    assert!(output.contains(&format!("read again with offset {}", shown + 1)));
}

#[tokio::test]
async fn huge_single_line_is_truncated_on_a_char_boundary() {
    let dir = fixture();
    fs::write(dir.path().join("min.js"), "é".repeat(4_000_000)).unwrap();
    let outcome = read_with(&dir, json!({"path": "min.js"}), 101).await;
    let output = outcome.output.unwrap();
    assert!(output.len() < 400, "{} bytes", output.len());
    assert!(!output.contains('\u{FFFD}'), "split a character: {output}");
    assert!(output.contains("[truncated: 8000002 bytes exceeded the 101 byte limit]"));
}

#[tokio::test]
async fn invalid_utf8_is_replaced_not_fatal() {
    let dir = fixture();
    let outcome = read(&dir, json!({"path": "latin1.txt"})).await;
    assert_eq!(outcome.output.as_deref(), Some("1\tcaf\u{FFFD}"));
}

#[tokio::test]
async fn an_empty_file_reads_as_empty() {
    let dir = fixture();
    let outcome = read(&dir, json!({"path": "empty.txt"})).await;
    assert_eq!(outcome.output.as_deref(), Some("(empty file)"));
}

#[tokio::test]
async fn failures_are_data_with_a_useful_message() {
    let dir = fixture();
    let cases = [
        (json!({"path": "nope.ts"}), "File not found"),
        (json!({"path": "src"}), "list_directory"),
        (json!({"path": "binary.bin"}), "binary"),
        (json!({"path": "src/app.ts", "offset": 99}), "past the end"),
        (json!({"path": "../../etc/passwd"}), "escapes the workspace"),
        (json!({"path": 42}), "Invalid arguments for read_file"),
        (json!({"path": "src/app.ts", "offset": 0}), "offset"),
        (json!({"path": "src/app.ts", "limit": 5001}), "limit"),
    ];
    for (args, needle) in cases {
        let outcome = read(&dir, args.clone()).await;
        assert!(!outcome.ok, "{args} succeeded");
        let error = outcome.error.unwrap();
        assert!(error.contains(needle), "{args}: {error}");
    }
}

// Windows has no FIFOs (named pipes live in another namespace).
#[cfg(unix)]
#[tokio::test]
async fn fifo_is_refused_without_blocking() {
    let dir = fixture();
    let made = std::process::Command::new("mkfifo")
        .arg(dir.path().join("pipe"))
        .status()
        .unwrap();
    assert!(made.success());

    let outcome = tokio::time::timeout(Duration::from_secs(5), read(&dir, json!({"path": "pipe"})))
        .await
        .expect("read_file blocked on a FIFO");
    assert!(outcome.error.unwrap().contains("not a regular file"));
}
