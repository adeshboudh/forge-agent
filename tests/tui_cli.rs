//! These drive the real program in a pseudo-terminal, with Unix-only plumbing
//! (see tests/support/tty.rs). Not run on Windows yet.
#![cfg(unix)]

//! `forge tui`, run as the real binary in a pseudo-terminal, against a session
//! that is really waiting on a real control socket. The unit tests draw into a
//! buffer; this is the check that the whole thing works as a program: raw
//! mode, the thread that blocks on the keyboard, and an answer typed with `y`
//! arriving at the session that asked.

#[allow(dead_code, reason = "this test does not use the mock model server")]
mod support;

use std::path::Path;
use std::time::Duration;

use forge::agent::events::{ApprovalChoice, Event, EventPayload};
use forge::security::permissions::{ApprovalRequest, Approver};
use forge::session::control::serve;
use serde_json::json;
use support::tty::Tty;
use tokio_util::sync::CancellationToken;

fn log(sessions: &Path, id: &str, payloads: Vec<EventPayload>) {
    let lines: Vec<String> = payloads
        .into_iter()
        .enumerate()
        .map(|(seq, payload)| {
            serde_json::to_string(&Event {
                seq: seq as u64,
                ts: "2026-12-14T10:00:00Z".into(),
                turn: 1,
                payload,
            })
            .unwrap()
        })
        .collect();
    std::fs::write(
        sessions.join(format!("{id}.jsonl")),
        lines.join("\n") + "\n",
    )
    .unwrap();
}

fn waiting_session(sessions: &Path, id: &str) {
    log(
        sessions,
        id,
        vec![
            EventPayload::RunStart {
                input: "build it".into(),
                cwd: "/w".into(),
                provider: "p".into(),
                model: "m".into(),
                context_window: None,
                mode: None,
            },
            EventPayload::UserMessage {
                text: "build it".into(),
            },
            EventPayload::ApprovalRequired {
                id: "call-1".into(),
                tool: "bash".into(),
                args: json!({"command": "make release"}),
                reason: "runs a command".into(),
            },
        ],
    );
}

fn sessions_dir(home: &Path) -> std::path::PathBuf {
    let dir = home.join(".forge-agent/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

#[tokio::test]
async fn enter_reaches_the_session_that_is_waiting_as_an_allow() {
    let home = tempfile::tempdir().unwrap();
    let sessions = sessions_dir(home.path());
    waiting_session(&sessions, "s1");
    let (_server, approver) = serve(&sessions, "s1", CancellationToken::new()).unwrap();
    let waiting = tokio::spawn(async move {
        approver
            .ask(ApprovalRequest {
                id: "call-1".into(),
                tool: "bash".into(),
                args: json!({"command": "make release"}),
                reason: "runs a command".into(),
            })
            .await
    });

    let mut tty = Tty::forge(home.path(), &[], &["tui", "--session", "s1"]);
    // The dialog shows the whole command before anyone can allow it.
    tty.wait_for("wants").await;
    // A space between words may be skipped by ratatui's frame diff, so each
    // needle is one word.
    tty.wait_for("release").await;
    // Enter ignores a question's first instant, so a stray press cannot allow.
    tokio::time::sleep(Duration::from_millis(700)).await;
    tty.send(b"\r");

    assert_eq!(within(waiting).await.unwrap(), ApprovalChoice::Allow);

    // Ctrl-C leaves (there is no list to go back to), and the exit is clean.
    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn leaving_the_view_does_not_touch_the_session() {
    let home = tempfile::tempdir().unwrap();
    let sessions = sessions_dir(home.path());
    waiting_session(&sessions, "s1");
    let cancel = CancellationToken::new();
    let (_server, _approver) = serve(&sessions, "s1", cancel.clone()).unwrap();

    let mut tty = Tty::forge(home.path(), &[], &["tui", "--session", "s1"]);
    tty.wait_for("wants").await;
    // Ctrl-C: in raw mode the terminal does not turn it into a signal.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!cancel.is_cancelled());
}

#[tokio::test]
async fn into_a_pipe_it_refuses_with_a_usage_error() {
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_forge"))
        .arg("tui")
        .env_clear()
        .env("HOME", home.path())
        .env("FORGE_SECRET_STORE", "file")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("needs a terminal"));
}

#[tokio::test]
async fn a_message_typed_in_the_watch_pane_reaches_the_running_session() {
    let home = tempfile::tempdir().unwrap();
    let sessions = sessions_dir(home.path());
    waiting_session(&sessions, "s1");
    let (server, _approver) = serve(&sessions, "s1", CancellationToken::new()).unwrap();
    let inbox = server.inbox();

    let mut tty = Tty::forge(home.path(), &[], &["tui", "--session", "s1"]);
    tty.wait_for("wants").await;
    // The input is always live and `y` and `q` are letters, not commands.
    // With the question open, a typed line is the reason for denying it.
    tty.send(b"yes quit\r");

    let mut got = Vec::new();
    for _ in 0..200 {
        got = inbox.drain();
        if !got.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(got, ["yes quit"]);
    tty.wait_for("queued").await;

    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

struct Compiling;

impl forge::session::terminals::Terminals for Compiling {
    fn list(&self) -> Vec<forge::session::terminals::TerminalInfo> {
        vec![forge::session::terminals::TerminalInfo {
            id: 1,
            command: "cargo-build".into(),
            running: true,
        }]
    }
    fn read(&self, _: u32) -> Option<forge::session::terminals::TerminalRead> {
        Some(forge::session::terminals::TerminalRead {
            screen: "Compiling-forge".into(),
            running: true,
            exit: None,
            log_trouble: None,
        })
    }
}

#[tokio::test]
async fn the_watch_pane_shows_a_terminal_the_session_is_running() {
    let home = tempfile::tempdir().unwrap();
    let sessions = sessions_dir(home.path());
    waiting_session(&sessions, "s1");
    let (server, _approver) = serve(&sessions, "s1", CancellationToken::new()).unwrap();
    server.offer_terminals(std::sync::Arc::new(Compiling));

    let mut tty = Tty::forge(home.path(), &[], &["tui", "--session", "s1"]);
    tty.wait_for("Compiling").await;
    tty.wait_for("pty").await;

    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

/// A terminal that remembers what a person typed.
#[derive(Default)]
struct Records(std::sync::Mutex<Vec<String>>);

impl forge::session::terminals::Terminals for Records {
    fn list(&self) -> Vec<forge::session::terminals::TerminalInfo> {
        vec![forge::session::terminals::TerminalInfo {
            id: 1,
            command: "python".into(),
            running: true,
        }]
    }
    fn read(&self, _: u32) -> Option<forge::session::terminals::TerminalRead> {
        Some(forge::session::terminals::TerminalRead {
            screen: String::new(),
            running: true,
            exit: None,
            log_trouble: None,
        })
    }
    fn write(&self, _: u32, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(text.to_owned());
        Ok(())
    }
}

#[tokio::test]
async fn a_line_typed_in_the_pane_arrives_at_the_terminal() {
    let home = tempfile::tempdir().unwrap();
    let sessions = sessions_dir(home.path());
    waiting_session(&sessions, "s1");
    let (server, _approver) = serve(&sessions, "s1", CancellationToken::new()).unwrap();
    let records = std::sync::Arc::new(Records::default());
    server.offer_terminals(records.clone());

    let mut tty = Tty::forge(home.path(), &[], &["tui", "--session", "s1"]);
    // The strip shows once the session has listed its terminals.
    tty.wait_for("pty").await;
    // F3 as a terminal sends it: ESC O R. Then a line, where y, n and q are
    // only letters.
    tty.send(b"\x1bOR");
    tty.send(b"yes q\r");

    for _ in 0..200 {
        if !records.0.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(*records.0.lock().unwrap(), ["yes q\n"]);

    // Ctrl-C is the program's while typing to it; Esc stops typing (apart
    // from the next key, or it reads as Alt+key), then Ctrl-C leaves.
    tty.send(b"\x1b");
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

/// The whole path a person takes: no session exists, `forge tui` asks what to
/// do, the task is typed, a real worker starts against a mock model, and its
/// answer shows on the watch pane. Nothing here is faked on the forge side.
#[tokio::test]
async fn a_typed_task_starts_the_agent_and_its_answer_shows() {
    let home = tempfile::tempdir().unwrap();
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "pineapple done"}}]});
    let mock = support::serve(vec![(200, body.to_string())]).await;

    let mut tty = Tty::forge(
        home.path(),
        &[
            ("FORGE_BASE_URL", mock.url.as_str()),
            ("MODEL_API_KEY", "k"),
        ],
        &["tui"],
    );
    tty.wait_for("agent").await;
    tty.send(b"say the word\r");
    tty.wait_for("pineapple").await;
    // Ctrl-C leaves; the session already finished, and forge says how to get back.
    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn a_slash_lists_the_commands_and_exit_leaves() {
    let home = tempfile::tempdir().unwrap();
    let mut tty = Tty::forge(home.path(), &[], &["tui"]);
    tty.wait_for("agent").await;
    tty.send(b"/");
    // The list names its commands, and no task was started by typing.
    tty.wait_for("sessions").await;
    tty.send(b"exit\r");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn a_pasted_line_break_stays_in_the_prompt_and_does_not_start_a_task() {
    let home = tempfile::tempdir().unwrap();
    let mut tty = Tty::forge(home.path(), &[], &["tui"]);
    tty.wait_for("agent").await;
    // The real check that forge asked the terminal to mark pastes: the escape
    // that turns it on (the markers below parse either way).
    assert!(
        tty.screen().contains("\x1b[?2004h"),
        "bracketed paste not enabled"
    );
    // A paste as a terminal sends it: wrapped in the bracketed-paste markers,
    // which forge asks for. Without them the \r would be an Enter keypress.
    tty.send(b"\x1b[200~first\r\nsecond\x1b[201~");
    tty.wait_for("2 lines").await;
    // Still the start screen, still asking, nothing started.
    let screen = tty.screen();
    assert!(screen.contains("what should the agent do?"), "{screen}");
    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
    // And off again on the way out, so the shell is not left in that mode.
    assert!(tty.screen().contains("\x1b[?2004l"));
}

/// A task of about 100,000 words, pasted whole: past the old 8,000-character
/// cap, past the socket's old 64 KiB, and past what one command-line argument
/// can hold. It must reach the model unchanged.
#[tokio::test]
async fn a_pasted_task_of_a_hundred_thousand_words_reaches_the_agent_whole() {
    let home = tempfile::tempdir().unwrap();
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "pineapple done"}}]});
    let mock = support::serve(vec![(200, body.to_string())]).await;
    let long = "alpha beta gamma delta\n".repeat(25_000);
    assert!(long.split_whitespace().count() >= 100_000);

    let mut tty = Tty::forge(
        home.path(),
        &[
            ("FORGE_BASE_URL", mock.url.as_str()),
            ("MODEL_API_KEY", "k"),
        ],
        &["tui"],
    );
    tty.wait_for("agent").await;
    let mut paste = b"\x1b[200~".to_vec();
    paste.extend(long.replace('\n', "\r").as_bytes());
    paste.extend(b"\x1b[201~");
    tty.send(&paste);
    tty.wait_for("25001").await; // the header line counts the lines pasted
    tty.send(b"\r");
    tty.wait_for("pineapple").await;

    let sessions = home.path().join(".forge-agent/sessions");
    let log = std::fs::read_dir(&sessions)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .expect("a session log");
    let first = std::fs::read_to_string(log).unwrap();
    let start: serde_json::Value = first
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|e| e["type"] == "run.start")
        .unwrap();
    // Trimmed at the ends, as a typed task is; nothing in the middle is lost.
    assert_eq!(start["input"].as_str().unwrap(), long.trim());
    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}
