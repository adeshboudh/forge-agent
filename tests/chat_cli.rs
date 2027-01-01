//! Drives the real program in a pseudo-terminal. Unix only for now.
#![cfg(unix)]

//! `forge` with no prompt, run as the real binary inside a pseudo-terminal.
//! A terminal is the point: the loop refuses anything else, Ctrl-C is a
//! signal only a terminal sends, and approvals are typed.

mod support;

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use support::tty::Tty;

/// The chat against a mock model: the one place a model URL goes in.
fn forge_chat(home: &Path, url: &str, args: &[&str]) -> Tty {
    Tty::forge(
        home,
        &[("FORGE_BASE_URL", url), ("MODEL_API_KEY", "k")],
        args,
    )
}

fn answer(text: &str) -> (u16, String) {
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": text}}]});
    (200, body.to_string())
}

fn runs(command: &str) -> (u16, String) {
    let args = json!({ "command": command }).to_string();
    let body = json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1",
        "type": "function", "function": {"name": "bash", "arguments": args}}]}}]});
    (200, body.to_string())
}

fn sent(mock: &support::Mock, request: usize) -> String {
    let seen = mock.seen.lock().unwrap();
    let body: &Value = &seen[request].body;
    body["messages"].to_string()
}

fn run_starts(home: &Path) -> usize {
    let mut total = 0;
    for entry in std::fs::read_dir(home.join(".forge-agent/sessions")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "jsonl") {
            total += std::fs::read_to_string(path)
                .unwrap()
                .matches("\"run.start\"")
                .count();
        }
    }
    total
}

#[tokio::test]
async fn each_line_is_a_turn_of_one_conversation() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![answer("ANSWER-ONE"), answer("ANSWER-TWO")]).await;
    let mut tty = forge_chat(home.path(), &mock.url, &["--plain"]);

    tty.wait_for("> ").await;
    tty.line("first question");
    tty.wait_for("ANSWER-ONE").await;
    tty.line("second question");
    tty.wait_for("ANSWER-TWO").await;
    tty.line("/exit");
    assert_eq!(tty.exit_code().await, 0);

    let second = sent(&mock, 1);
    for part in ["first question", "ANSWER-ONE", "second question"] {
        assert!(second.contains(part), "{part} missing from {second}");
    }
    assert_eq!(run_starts(home.path()), 2);
    let sessions = std::fs::read_dir(home.path().join(".forge-agent/sessions"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "jsonl")
        })
        .count();
    assert_eq!(sessions, 1, "one chat is one session");
}

#[tokio::test]
async fn an_approval_is_answered_at_the_same_prompt() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![runs("touch ran-marker"), answer("DONE-ANSWER")]).await;
    let mut tty = forge_chat(home.path(), &mock.url, &["--plain", "--mode", "work"]);

    tty.wait_for("> ").await;
    tty.line("please run it");
    tty.wait_for("Allow?").await;
    assert!(
        !home.path().join("ran-marker").exists(),
        "nothing runs unapproved"
    );
    tty.line("y");
    tty.wait_for("DONE-ANSWER").await;
    assert!(home.path().join("ran-marker").exists());

    tty.line("/exit");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn ctrl_c_stops_the_run_and_the_next_line_is_not_swallowed() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![runs("touch ran-marker"), answer("AFTER-ANSWER")]).await;
    let mut tty = forge_chat(home.path(), &mock.url, &["--plain", "--mode", "work"]);

    tty.wait_for("> ").await;
    tty.line("please run it");
    tty.wait_for("Allow?").await;

    // Stop the run while the approval question is waiting for a typed answer.
    // That question must not stay behind reading the next line you type.
    tty.send(&[0x03]);
    tty.wait_for("stopped: Cancelled").await;
    let after_stop = tty.screen().len();
    tty.wait_after(after_stop.saturating_sub(40), "> ").await;

    tty.line("after the interruption");
    tty.wait_for("AFTER-ANSWER").await;
    assert!(
        sent(&mock, 1).contains("after the interruption"),
        "the line never reached the model"
    );
    assert!(!home.path().join("ran-marker").exists());

    tty.line("/exit");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn ctrl_d_leaves() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![]).await;
    let mut tty = forge_chat(home.path(), &mock.url, &["--plain"]);
    tty.wait_for("> ").await;
    tty.send(&[0x04]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn ctrl_c_at_the_prompt_leaves() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![]).await;
    let mut tty = forge_chat(home.path(), &mock.url, &["--plain"]);
    tty.wait_for("> ").await;
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn resume_without_a_prompt_continues_that_session() {
    let home = tempfile::tempdir().unwrap();
    let first = support::serve(vec![answer("EARLIER-ANSWER")]).await;
    let mut tty = forge_chat(home.path(), &first.url, &["--detach", "earlier question"]);
    assert_eq!(tty.exit_code().await, 0);
    // The program may be over before the thread that reads the terminal has
    // passed on its last line.
    let mut id = None;
    for _ in 0..100 {
        let screen = tty.screen();
        let whole = screen.rsplit_once('\n').map_or("", |(lines, _)| lines);
        let line = whole.lines().find(|l| !l.trim().is_empty() && !l.contains("forge:"));
        id = line.map(|l| l.trim().to_owned());
        if id.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let id = id.expect("forge printed the session's id");

    // The detached run finishes on its own.
    for _ in 0..100 {
        if run_starts(home.path()) == 1
            && std::fs::read_to_string(
                home.path()
                    .join(format!(".forge-agent/sessions/{id}.jsonl")),
            )
            .unwrap()
            .contains("run.end")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let second = support::serve(vec![answer("LATER-ANSWER")]).await;
    let mut chat = forge_chat(home.path(), &second.url, &["--resume", &id]);
    chat.wait_for("> ").await;
    chat.line("later question");
    chat.wait_for("LATER-ANSWER").await;
    chat.line("/exit");
    assert_eq!(chat.exit_code().await, 0);

    let said = sent(&second, 0);
    assert!(
        said.contains("earlier question") && said.contains("EARLIER-ANSWER"),
        "{said}"
    );
    assert_eq!(run_starts(home.path()), 2);
}
