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

/// One run where the model asks to run a command that leaves a file behind,
/// with nobody at a terminal. Returns whether the command ran.
async fn command_ran_unattended(shell: &str, extra: &[&str]) -> bool {
    let home = tempfile::tempdir().unwrap();
    let args = json!({ "command": shell }).to_string();
    let call = json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
        "function": {"name": "bash", "arguments": args}}]}}]});
    let done = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "done"}}]});
    let mock = support::serve(vec![(200, call.to_string()), (200, done.to_string())]).await;
    let mut command = forge(home.path(), &mock.url, Some("k"));
    command.args(extra).arg("make a marker");
    // Piped stdin is how a container run looks: nobody can answer a question.
    command.stdin(std::process::Stdio::null());
    assert!(output(command).await.status.success());
    home.path().join("marker.txt").exists()
}

#[tokio::test]
async fn unattended_only_what_cannot_be_undone_is_refused_and_nothing_is_in_sandbox_mode() {
    let harmless = "echo ran> marker.txt";
    let deletes = "echo ran> marker.txt; rm old.txt";
    for mode in ["work", "full"] {
        let mode = ["--mode", mode];
        assert!(command_ran_unattended(harmless, &mode).await, "{mode:?}");
        assert!(
            !command_ran_unattended(deletes, &mode).await,
            "{mode:?}: nobody to ask means no"
        );
    }
    assert!(!command_ran_unattended(harmless, &["--mode", "plan"]).await);
    assert!(command_ran_unattended(deletes, &["--mode", "sandbox"]).await);
}

#[tokio::test]
async fn max_turns_ends_a_run_that_would_go_on() {
    let home = tempfile::tempdir().unwrap();
    // The model asks for a tool every time, so only the limit can stop it.
    let call = json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
        "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}}]}}]});
    fs::write(home.path().join("a.txt"), "x").unwrap();
    let mock = support::serve(vec![(200, call.to_string()); 5]).await;
    let mut command = forge(home.path(), &mock.url, Some("k"));
    command.args(["--max-turns", "2", "loop"]);
    let done = output(command).await;
    assert!(
        !done.status.success(),
        "a run that hit its limit did not finish"
    );
    assert_eq!(mock.seen.lock().unwrap().len(), 2, "two turns, then stop");
}
