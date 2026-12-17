//! `forge ps`, run as the real binary.

mod support;

use std::path::Path;
use std::process::{Command, Output};

use serde_json::json;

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

/// Run one prompt to completion and return the session id forge printed.
async fn session(home: &Path, prompt: &str) -> String {
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "done"}}]});
    let mock = support::serve(vec![(200, body.to_string())]).await;
    let mut command = forge(home, &mock.url, true);
    command.arg(prompt);
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));
    text(&done.stderr)
        .lines()
        .find_map(|l| l.strip_prefix("session: "))
        .unwrap()
        .trim()
        .to_owned()
}

#[tokio::test]
async fn ps_lists_sessions_and_needs_no_api_key() {
    let home = tempfile::tempdir().unwrap();
    let first = session(home.path(), "explain the parser").await;
    let second = session(home.path(), "add a test").await;

    // No key, no server: listing sessions must not depend on the model.
    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", false);
    command.arg("ps");
    let done = output(command).await;
    let (stdout, stderr) = (text(&done.stdout), text(&done.stderr));

    assert!(done.status.success(), "{stderr}");
    for (id, prompt) in [(&first, "explain the parser"), (&second, "add a test")] {
        let row = stdout
            .lines()
            .find(|l| l.contains(id.as_str()))
            .unwrap_or_else(|| panic!("{id} is missing from:\n{stdout}"));
        assert!(row.contains("completed") && row.contains(prompt), "{row}");
    }
    assert!(stdout.lines().next().unwrap().starts_with("ID"), "{stdout}");
}

#[tokio::test]
async fn ps_with_nothing_to_list_says_so() {
    let home = tempfile::tempdir().unwrap();
    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", false);
    command.arg("ps");
    let done = output(command).await;
    assert!(done.status.success());
    assert!(text(&done.stdout).contains("no sessions"));
}

#[tokio::test]
async fn without_a_prompt_forge_wants_a_terminal_to_chat_on() {
    // A chat needs a person: approvals are typed and Ctrl-C is a keypress.
    // Piped input must refuse, not guess.
    let home = tempfile::tempdir().unwrap();
    let command = forge(home.path(), "http://127.0.0.1:1/v1", true);
    let done = output(command).await;
    assert!(!done.status.success());
    let said = text(&done.stderr);
    assert!(
        said.contains("not a terminal") && said.contains("forge \"...\""),
        "{said}"
    );
}

#[tokio::test]
async fn a_background_session_cannot_be_a_chat() {
    let home = tempfile::tempdir().unwrap();
    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", true);
    command.arg("--detach");
    let done = output(command).await;
    assert!(!done.status.success());
    assert!(
        text(&done.stderr).contains("needs a prompt"),
        "{}",
        text(&done.stderr)
    );
}
