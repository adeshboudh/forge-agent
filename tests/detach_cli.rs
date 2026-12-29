//! Detached sessions, `forge attach` and `forge cancel`, run as the real
//! binary against a mock model server.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use forge::session::control::{Request, send};
use serde_json::{Value, json};

fn forge(home: &Path, url: &str, key: bool) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_forge"));
    command
        .env_clear()
        .envs(support::os_basics())
        .env("HOME", home)
        .env("FORGE_SECRET_STORE", "file")
        .env("FORGE_BASE_URL", url)
        .current_dir(home);
    if key {
        command.env("MODEL_API_KEY", "k");
    }
    command
}

async fn output(mut command: Command) -> Output {
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn sessions(home: &Path) -> PathBuf {
    home.join(".forge-agent/sessions")
}

fn answer(text: &str) -> (u16, String) {
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": text}}]});
    (200, body.to_string())
}

/// The model asks to run `command` through the bash tool.
fn runs(command: &str) -> (u16, String) {
    let args = json!({ "command": command }).to_string();
    let body = json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1",
        "type": "function", "function": {"name": "bash", "arguments": args}}]}}]});
    (200, body.to_string())
}

fn log(home: &Path, id: &str) -> Vec<Value> {
    std::fs::read_to_string(sessions(home).join(format!("{id}.jsonl")))
        .map(|text| {
            text.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        })
        .unwrap_or_default()
}

fn has(home: &Path, id: &str, kind: &str) -> bool {
    log(home, id).iter().any(|e| e["type"] == kind)
}

async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..300 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Start a detached session and return its id.
async fn detach(home: &Path, url: &str, prompt: &str) -> String {
    let mut command = forge(home, url, true);
    // `work` asks about every command, which is what these tests wait for.
    command.args(["--mode", "work", "--detach", prompt]);
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));
    text(&done.stdout).trim().to_owned()
}

async fn ps(home: &Path) -> String {
    let command = forge(home, "http://127.0.0.1:1/v1", false);
    let mut command = command;
    command.arg("ps");
    text(&output(command).await.stdout)
}

fn approve(allow: bool) -> Request {
    Request::Approve {
        id: "c1".into(),
        allow,
        always: false,
    }
}

#[tokio::test]
async fn detach_returns_at_once_and_the_session_finishes_on_its_own() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![answer("all done")]).await;
    let mut command = forge(home.path(), &mock.url, true);
    command.args(["--detach", "go"]);
    let done = output(command).await;

    assert!(done.status.success(), "{}", text(&done.stderr));
    let id = text(&done.stdout).trim().to_owned();
    assert!(
        !id.is_empty() && !id.contains(char::is_whitespace),
        "{id:?}"
    );
    assert!(
        !text(&done.stdout).contains("all done"),
        "the parent prints only the id"
    );

    eventually("the run to end", || has(home.path(), &id, "run.end")).await;
    assert!(ps(home.path()).await.contains("completed"));
}

#[tokio::test]
async fn a_detached_session_waits_for_approval_and_goes_on_when_given_it() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![runs("touch ran-marker"), answer("ran it")]).await;
    let id = detach(home.path(), &mock.url, "run it").await;

    eventually("the approval question", || {
        has(home.path(), &id, "approval.required")
    })
    .await;
    assert!(ps(home.path()).await.contains("waiting_approval"));
    assert!(
        !home.path().join("ran-marker").exists(),
        "nothing runs unapproved"
    );

    send(&sessions(home.path()), &id, &approve(true))
        .await
        .unwrap();
    eventually("the run to end", || has(home.path(), &id, "run.end")).await;

    assert!(
        home.path().join("ran-marker").exists(),
        "an approved command runs"
    );
    assert!(ps(home.path()).await.contains("completed"));
}

#[tokio::test]
async fn a_denial_means_the_command_never_runs() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![runs("touch ran-marker"), answer("understood")]).await;
    let id = detach(home.path(), &mock.url, "run it").await;

    eventually("the approval question", || {
        has(home.path(), &id, "approval.required")
    })
    .await;
    send(&sessions(home.path()), &id, &approve(false))
        .await
        .unwrap();
    eventually("the run to end", || has(home.path(), &id, "run.end")).await;

    assert!(!home.path().join("ran-marker").exists());
}

#[tokio::test]
async fn cancel_stops_a_session_that_is_waiting() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![runs("touch ran-marker")]).await;
    let id = detach(home.path(), &mock.url, "run it").await;
    eventually("the approval question", || {
        has(home.path(), &id, "approval.required")
    })
    .await;

    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", false);
    command.args(["cancel", &id]);
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));

    eventually("the run to end", || has(home.path(), &id, "run.end")).await;
    let end = log(home.path(), &id)
        .into_iter()
        .rfind(|e| e["type"] == "run.end")
        .unwrap();
    assert_eq!(end["reason"], "cancelled");
    assert!(ps(home.path()).await.contains("cancelled"));
    assert!(!home.path().join("ran-marker").exists());
}

#[tokio::test]
async fn cancelling_what_is_not_running_says_so() {
    let home = tempfile::tempdir().unwrap();
    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", false);
    command.args(["cancel", "no-such-session"]);
    let done = output(command).await;
    assert!(!done.status.success());
    assert!(
        text(&done.stderr).contains("not running"),
        "{}",
        text(&done.stderr)
    );
}

#[tokio::test]
async fn a_detached_start_that_fails_says_why_instead_of_hanging() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![]).await;
    let mut command = forge(home.path(), &mock.url, true);
    command.args(["--detach", "--resume", "no-such-session", "hello"]);
    let done = output(command).await;
    assert!(!done.status.success());
    assert!(
        text(&done.stderr).contains("no session"),
        "{}",
        text(&done.stderr)
    );
}

#[tokio::test]
async fn attach_replays_a_finished_session() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![answer("all done")]).await;
    let id = detach(home.path(), &mock.url, "go").await;
    eventually("the run to end", || has(home.path(), &id, "run.end")).await;

    // No key: watching a session does not involve the model.
    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", false);
    command.args(["attach", &id]);
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));
    assert!(
        text(&done.stdout).contains("all done"),
        "{}",
        text(&done.stdout)
    );
}

#[tokio::test]
async fn a_piped_attach_follows_a_live_session_but_never_answers_for_you() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![runs("touch ran-marker"), answer("ran it")]).await;
    let id = detach(home.path(), &mock.url, "run it").await;

    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", false);
    command
        .args(["attach", &id])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let attached = command.spawn().unwrap();

    eventually("the approval question", || {
        has(home.path(), &id, "approval.required")
    })
    .await;
    // Give a wrongly eager attach time to answer.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !has(home.path(), &id, "approval.decision"),
        "attach must not answer without a terminal"
    );
    assert!(!home.path().join("ran-marker").exists());

    send(&sessions(home.path()), &id, &approve(true))
        .await
        .unwrap();
    let done = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::task::spawn_blocking(move || attached.wait_with_output().unwrap()),
    )
    .await
    .expect("attach did not end with the run")
    .unwrap();

    assert!(done.status.success(), "{}", text(&done.stderr));
    assert!(
        text(&done.stdout).contains("ran it"),
        "{}",
        text(&done.stdout)
    );
    assert!(
        text(&done.stderr).contains("waiting for approval"),
        "{}",
        text(&done.stderr)
    );
    assert!(home.path().join("ran-marker").exists());
}

#[tokio::test]
async fn a_session_that_fails_instantly_was_still_started() {
    // The model rejects the key, so the run ends in an error before the parent
    // has even polled. The session exists and says why it failed; reporting a
    // failed start would hide that.
    let home = tempfile::tempdir().unwrap();
    let rejected = (401, json!({"error": {"message": "bad key"}}).to_string());
    let mock = support::serve(vec![rejected]).await;
    let id = detach(home.path(), &mock.url, "go").await;

    eventually("the run to end", || has(home.path(), &id, "run.end")).await;
    assert!(ps(home.path()).await.contains("failed"));
}

/// What the session was asked, as its log recorded it.
fn asked(home: &Path, id: &str) -> String {
    log(home, id)
        .iter()
        .find(|e| e["type"] == "run.start")
        .and_then(|e| e["input"].as_str())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn a_prompt_too_long_for_a_command_line_comes_from_a_file_and_the_file_is_deleted() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![answer("read it all")]).await;
    // Over Linux's 128 KiB limit for one argument: this could not be an argument.
    let long = "word ".repeat(60_000);
    assert!(long.len() > 128 * 1024);
    let file = home.path().join("p.txt");
    std::fs::write(&file, &long).unwrap();

    let mut command = forge(home.path(), &mock.url, true);
    command.args(["--worker", "w1", "--prompt-file"]).arg(&file);
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));

    assert_eq!(
        asked(home.path(), "w1"),
        long,
        "the whole prompt, unchanged"
    );
    assert!(!file.exists(), "a private prompt is not left lying about");
}

#[tokio::test]
async fn a_missing_prompt_file_is_an_error_naming_it() {
    let home = tempfile::tempdir().unwrap();
    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", true);
    command.args(["--worker", "w2", "--prompt-file", "/nonexistent/p.txt"]);
    let done = output(command).await;
    assert!(!done.status.success());
    assert!(
        text(&done.stderr).contains("/nonexistent/p.txt"),
        "{}",
        text(&done.stderr)
    );
}

#[tokio::test]
async fn a_task_that_starts_with_a_dash_is_the_task_not_a_flag() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![answer("ok")]).await;
    let mut command = forge(home.path(), &mock.url, true);
    command.args(["--detach", "--", "--no-color is the flag to add"]);
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));
    let id = text(&done.stdout).trim().to_owned();
    eventually("the run to start", || has(home.path(), &id, "run.start")).await;
    assert_eq!(asked(home.path(), &id), "--no-color is the flag to add");
}

/// What the TUI does when you answer a session whose run has ended: start a
/// worker on the same log with `--resume <id>` and the message as its task.
#[tokio::test]
async fn a_finished_session_takes_a_second_message_as_a_new_run_in_the_same_log() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![answer("first answer"), answer("second answer")]).await;
    let id = detach(home.path(), &mock.url, "one").await;
    eventually("the first run to end", || has(home.path(), &id, "run.end")).await;

    let mut command = forge(home.path(), &mock.url, true);
    command.args(["--detach", "--resume", &id, "two"]);
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));
    assert_eq!(text(&done.stdout).trim(), id, "the same session");

    eventually("the second run to end", || {
        log(home.path(), &id)
            .iter()
            .filter(|e| e["type"] == "run.end")
            .count()
            == 2
    })
    .await;
    let said: Vec<String> = log(home.path(), &id)
        .iter()
        .filter(|e| e["type"] == "user.message")
        .map(|e| e["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(said, ["one", "two"]);
}
