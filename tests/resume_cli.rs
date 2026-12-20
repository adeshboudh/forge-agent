//! `forge --resume`, run as the real binary against a mock model server.

mod support;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::json;

fn forge(home: &Path, url: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_forge"));
    command
        .env_clear()
        .envs(support::os_basics())
        .env("HOME", home)
        .env("FORGE_SECRET_STORE", "file")
        .env("FORGE_BASE_URL", url)
        .env("MODEL_API_KEY", "k")
        .current_dir(home);
    command
}

async fn output(mut command: Command) -> Output {
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

fn answer(text: &str) -> (u16, String) {
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": text}}]});
    (200, body.to_string())
}

fn stderr(done: &Output) -> String {
    String::from_utf8_lossy(&done.stderr).into_owned()
}

/// The id forge printed for the session it started.
fn session_id(stderr: &str) -> String {
    stderr
        .lines()
        .find_map(|l| l.strip_prefix("session: "))
        .unwrap_or_else(|| panic!("forge did not print a session id:\n{stderr}"))
        .trim()
        .to_owned()
}

fn run_starts(home: &Path, id: &str) -> usize {
    let log = home.join(format!(".forge-agent/sessions/{id}.jsonl"));
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|l| l.contains("\"run.start\""))
        .count()
}

/// Start a session that asked "first question" and was answered "first answer".
async fn first_session(home: &Path) -> String {
    let mock = support::serve(vec![answer("first answer")]).await;
    let mut command = forge(home, &mock.url);
    command.arg("first question");
    let done = output(command).await;
    assert!(done.status.success(), "{}", stderr(&done));
    session_id(&stderr(&done))
}

#[tokio::test]
async fn resuming_sends_the_earlier_conversation_with_the_new_question() {
    let home = tempfile::tempdir().unwrap();
    let id = first_session(home.path()).await;

    let mock = support::serve(vec![answer("second answer")]).await;
    let mut command = forge(home.path(), &mock.url);
    command.args(["--resume", &id, "second question"]);
    let done = output(command).await;
    assert!(done.status.success(), "{}", stderr(&done));

    let sent = mock.seen.lock().unwrap()[0].body["messages"].to_string();
    assert!(sent.contains("first question"), "{sent}");
    assert!(sent.contains("first answer"), "{sent}");
    assert!(sent.contains("second question"), "{sent}");
    assert_eq!(run_starts(home.path(), &id), 2, "one session, two runs");
}

#[tokio::test]
async fn a_resumed_session_keeps_its_id() {
    let home = tempfile::tempdir().unwrap();
    let id = first_session(home.path()).await;
    let mock = support::serve(vec![answer("ok")]).await;
    let mut command = forge(home.path(), &mock.url);
    command.args(["--resume", &id, "again"]);
    let done = output(command).await;
    assert_eq!(session_id(&stderr(&done)), id);
}

#[tokio::test]
async fn a_session_cannot_be_resumed_from_another_directory() {
    let home = tempfile::tempdir().unwrap();
    let id = first_session(home.path()).await;
    let elsewhere = tempfile::tempdir().unwrap();

    let mock = support::serve(vec![answer("never asked")]).await;
    let mut command = forge(home.path(), &mock.url);
    command
        .current_dir(elsewhere.path())
        .args(["--resume", &id, "edit the file"]);
    let done = output(command).await;

    assert!(!done.status.success());
    assert!(stderr(&done).contains("started in"), "{}", stderr(&done));
    assert!(
        mock.seen.lock().unwrap().is_empty(),
        "the model was not called"
    );
    assert_eq!(run_starts(home.path(), &id), 1, "nothing was appended");
}

#[tokio::test]
async fn an_unknown_session_is_an_error_not_a_new_session() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![]).await;
    let mut command = forge(home.path(), &mock.url);
    command.args(["--resume", "no-such-session", "hello"]);
    let done = output(command).await;
    assert!(!done.status.success());
    assert!(stderr(&done).contains("no session"), "{}", stderr(&done));
}
