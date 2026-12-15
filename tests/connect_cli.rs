//! `/connect` in the real binary, in a real terminal, against a mock provider.
//!
//! Unit tests with a fake `Input` cannot show that the terminal's echo is off,
//! that the file is private, or that a later session picks the choice up. This
//! does.

mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use forge::providers::credentials::Credentials;
use forge::providers::selection::Selection;
use serde_json::{Value, json};
use support::tty::Tty;

/// Lowercase on purpose: the mock lower-cases request headers.
const KEY: &str = "sk-e2e-0123456789abcdef";

fn models(ids: &[&str]) -> (u16, String) {
    let data: Vec<Value> = ids.iter().map(|id| json!({"id": id})).collect();
    (200, json!({"object": "list", "data": data}).to_string())
}

/// The model calls the probe tool, the way `qualify` hopes it will.
fn calls_probe() -> (u16, String) {
    let args = json!({"word": "forge"}).to_string();
    let body = json!({
        "choices": [{"finish_reason": "tool_calls", "message": {
            "role": "assistant", "content": null, "tool_calls": [{"id": "c1",
            "type": "function", "function": {"name": "probe_echo", "arguments": args}}]}}],
        "usage": {"prompt_tokens": 30, "completion_tokens": 8, "total_tokens": 38}
    });
    (200, body.to_string())
}

fn answers(text: &str) -> (u16, String) {
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": text}}]});
    (200, body.to_string())
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn everything_under(dir: &Path) -> String {
    let mut all = String::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all += &everything_under(&path);
        } else {
            all += &String::from_utf8_lossy(&fs::read(&path).unwrap());
        }
    }
    all
}

#[tokio::test]
async fn connecting_hides_the_key_stores_it_privately_and_keeps_it_out_of_the_log() {
    let home = tempfile::tempdir().unwrap();
    // The list, then the two probe requests.
    let mock = support::serve(vec![
        models(&["gpt-test", "gpt-other"]),
        calls_probe(),
        answers("forge"),
    ])
    .await;
    // MODEL_API_KEY lets the chat start at all; /connect is about to replace it.
    let mut tty = Tty::forge(
        home.path(),
        &[("FORGE_BASE_URL", &mock.url), ("MODEL_API_KEY", "starter")],
        &[],
    );
    tty.wait_for("> ").await;
    tty.line("/connect openai");
    tty.wait_for("hidden").await;
    // Sent at once, as a paste would be.
    tty.line(KEY);
    tty.wait_for("model (number").await;
    // The list is sorted, so gpt-test is second.
    tty.line("2");
    tty.wait_for("connected OpenAI").await;

    // The control: this terminal does echo what it is typed, so the absence
    // below means something. The command line was typed in the open.
    let screen = tty.screen();
    assert!(screen.contains("/connect openai"), "{screen}");
    assert!(
        !screen.contains(KEY),
        "the key was echoed to the screen:\n{screen}"
    );

    // Stored, and readable by this user only.
    let dir = home.path().join(".forge-agent");
    assert_eq!(mode(&dir.join("credentials.json")), 0o600);
    let stored = Credentials::in_dir(&dir).get("openai").unwrap().unwrap();
    assert_eq!(stored.expose(), KEY);
    let chosen = Selection::in_dir(&dir).selected().unwrap().unwrap();
    assert_eq!(
        (chosen.provider.as_str(), chosen.model.as_str()),
        ("openai", "gpt-test")
    );
    assert_eq!(
        Selection::in_dir(&dir).verified("openai").unwrap(),
        ["gpt-test"]
    );

    // The key went to the provider, and as the bearer token each time.
    let seen = mock.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    for request in &seen {
        assert!(
            request
                .head
                .contains(&format!("authorization: bearer {KEY}")),
            "{}",
            request.head
        );
    }

    tty.line("/exit");
    assert_eq!(tty.exit_code().await, 0);

    // The session log is permanent and is what a model is shown. The key and
    // the command that supplied it are in neither.
    let sessions = everything_under(&dir.join("sessions"));
    assert!(!sessions.contains(KEY), "the key is in the session log");
    assert!(!sessions.contains("/connect"), "a command became a message");
    assert!(!sessions.contains("user.message"), "{sessions}");
}

#[tokio::test]
async fn a_model_that_fails_the_probe_leaves_nothing_behind() {
    let home = tempfile::tempdir().unwrap();
    // The model answers in text instead of calling the tool.
    let mock = support::serve(vec![models(&["gpt-test"]), answers("Sure!")]).await;
    let mut tty = Tty::forge(
        home.path(),
        &[("FORGE_BASE_URL", &mock.url), ("MODEL_API_KEY", "starter")],
        &[],
    );
    tty.wait_for("> ").await;
    tty.line("/connect openai");
    tty.wait_for("hidden").await;
    tty.line(KEY);
    tty.wait_for("model (number").await;
    tty.line("1");
    tty.wait_for("does not fit").await;
    tty.line("/exit");
    assert_eq!(tty.exit_code().await, 0);

    let dir = home.path().join(".forge-agent");
    assert!(
        !dir.join("credentials.json").exists(),
        "a key was kept for a model that failed"
    );
    assert!(!dir.join("selection.json").exists());
}

#[tokio::test]
async fn a_new_session_uses_the_provider_key_and_model_that_were_chosen() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".forge-agent");
    Credentials::in_dir(&dir).set("openai", KEY).unwrap();
    Selection::in_dir(&dir)
        .select("openai", "gpt-test")
        .unwrap();

    let mock = support::serve(vec![answers("hello from the chosen model")]).await;
    // No MODEL_API_KEY: the stored key is the only one there is.
    let mut tty = Tty::forge(home.path(), &[("FORGE_BASE_URL", &mock.url)], &["say hi"]);
    tty.wait_for("hello from the chosen model").await;
    assert_eq!(tty.exit_code().await, 0);

    let seen = mock.seen.lock().unwrap().clone();
    assert_eq!(seen[0].body["model"], "gpt-test");
    assert!(
        seen[0]
            .head
            .contains(&format!("authorization: bearer {KEY}"))
    );
    // And the log says which provider answered.
    assert!(everything_under(&dir.join("sessions")).contains("\"provider\":\"openai\""));
}

#[tokio::test]
async fn logout_removes_the_key_and_the_next_session_has_none() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".forge-agent");
    Credentials::in_dir(&dir).set("openai", KEY).unwrap();
    Selection::in_dir(&dir)
        .select("openai", "gpt-test")
        .unwrap();

    let mock = support::serve(vec![]).await;
    let mut tty = Tty::forge(
        home.path(),
        &[
            ("FORGE_BASE_URL", &mock.url),
            ("OPENAI_API_KEY", "from-env"),
        ],
        &[],
    );
    tty.wait_for("> ").await;
    tty.line("/logout");
    tty.wait_for("removed the stored key for openai").await;
    // The environment still provides one, and the user is told.
    tty.wait_for("OPENAI_API_KEY is still set").await;
    tty.line("/exit");
    assert_eq!(tty.exit_code().await, 0);
    assert_eq!(Credentials::in_dir(&dir).get("openai").unwrap(), None);
    assert_eq!(Selection::in_dir(&dir).selected().unwrap(), None);
}
