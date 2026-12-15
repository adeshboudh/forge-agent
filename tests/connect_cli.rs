//! `/connect` state picked up by a later session: the real binary, a real
//! terminal, a mock provider. Ticket #13 deleted the line chat that the other
//! `/connect` tests drove; those behaviours are covered from the workspace
//! chat pane now (see docs/notes/old-tui-parity.md). What stays here needs a
//! real process: a new headless session reads the stored provider, key and
//! model.

mod support;

use std::fs;
use std::path::Path;

use forge::providers::credentials::Credentials;
use forge::providers::selection::Selection;
use serde_json::json;
use support::tty::Tty;

/// Lowercase on purpose: the mock lower-cases request headers.
const KEY: &str = "sk-e2e-0123456789abcdef";

fn answers(text: &str) -> (u16, String) {
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": text}}]});
    (200, body.to_string())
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
