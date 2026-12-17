//! Runs the real binary against a mock model server.

mod support;

use std::fs;
use std::process::{Command, Output};

use serde_json::json;

fn forge(home: &std::path::Path, url: &str, key: Option<&str>) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_forge"));
    command
        .env_clear()
        .envs(support::os_basics())
        .env("HOME", home)
        .env("FORGE_SECRET_STORE", "file")
        .env("FORGE_BASE_URL", url)
        .current_dir(home);
    if let Some(key) = key {
        command.env("MODEL_API_KEY", key);
    }
    command
}

async fn output(mut command: Command) -> Output {
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn reads_a_file_and_answers() {
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join("note.txt"), "the sky is green\n").unwrap();
    let tool_call = json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
        "function": {"name": "read_file", "arguments": "{\"path\":\"note.txt\"}"}}]}}]});
    // An escape sequence that would clear the screen if printed raw.
    let answer = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "It says green.\u{1b}[2J"}}]});
    let mock = support::serve(vec![
        (200, tool_call.to_string()),
        (200, answer.to_string()),
    ])
    .await;

    let mut command = forge(home.path(), &mock.url, Some("k"));
    command.arg("what colour?");
    let done = output(command).await;
    let (stdout, stderr) = (
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr),
    );

    assert!(done.status.success(), "{stderr}");
    assert!(stdout.contains("It says green."), "{stdout}");
    assert!(
        !stdout.contains('\u{1b}'),
        "raw escape reached the terminal"
    );
    assert!(stderr.contains("read_file"), "{stderr}");
    // The default model's data terms are stated on every run.
    assert!(stderr.contains("train"), "{stderr}");

    let second = mock.seen.lock().unwrap()[1].body.clone();
    let result = second["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(result["role"], "tool");
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("the sky is green")
    );

    let sessions = home.path().join(".forge-agent/sessions");
    let logs = fs::read_dir(sessions)
        .unwrap()
        .filter(|f| {
            f.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|e| e == "jsonl")
        })
        .count();
    assert_eq!(logs, 1);
}

#[tokio::test]
async fn a_missing_key_or_prompt_is_a_usage_error() {
    let home = tempfile::tempdir().unwrap();

    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", None);
    command.arg("hi");
    let done = output(command).await;
    assert_eq!(done.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&done.stderr).contains("MODEL_API_KEY"));

    let done = output(forge(home.path(), "http://127.0.0.1:1/v1", Some("k"))).await;
    assert_eq!(done.status.code(), Some(2));
}

#[tokio::test]
async fn a_failed_run_exits_nonzero_and_says_why() {
    let home = tempfile::tempdir().unwrap();
    let body = json!({"error": {"message": "Unauthorized", "type": "authentication_error"}});
    let mock = support::serve(vec![(401, body.to_string())]).await;
    let mut command = forge(home.path(), &mock.url, Some("bad"));
    command.arg("hi");
    let done = output(command).await;

    assert_eq!(done.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&done.stderr).contains("Unauthorized"));
}
