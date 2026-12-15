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
async fn a_typed_y_reaches_the_session_that_is_waiting() {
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

    let mut tty = Tty::forge(home.path(), &[], &["tui"]);
    tty.wait_for("Sessions").await;
    tty.wait_for("build").await;
    tty.send(b"\r");
    // The dialog shows the whole command before anyone can allow it.
    tty.wait_for("wants").await;
    // A space between words may be skipped by ratatui's frame diff, so each
    // needle is one word.
    tty.wait_for("release").await;
    tty.send(b"y");

    assert_eq!(within(waiting).await.unwrap(), ApprovalChoice::Allow);

    // `q` goes back to the list, a second `q` leaves, and the exit is clean.
    tty.send(b"q");
    tty.send(b"q");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn leaving_the_view_does_not_touch_the_session() {
    let home = tempfile::tempdir().unwrap();
    let sessions = sessions_dir(home.path());
    waiting_session(&sessions, "s1");
    let cancel = CancellationToken::new();
    let (_server, _approver) = serve(&sessions, "s1", cancel.clone()).unwrap();

    let mut tty = Tty::forge(home.path(), &[], &["tui"]);
    tty.wait_for("build").await;
    tty.send(b"\r");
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

    let mut tty = Tty::forge(home.path(), &[], &["tui"]);
    tty.wait_for("build").await;
    tty.send(b"\r");
    tty.wait_for("wants").await;
    // `i` starts typing; after that `y` and `q` are letters, not commands.
    tty.send(b"i");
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

    // Still running: neither letter did anything. Esc stops typing, `q` goes
    // back, a second `q` leaves.
    tty.send(b"\x1b");
    // Esc and `q` in one write would arrive as the single key Alt-q; a person
    // types them apart.
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.send(b"q");
    tty.send(b"q");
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
    fn read(&self, _: u32, from: u64) -> Option<forge::session::terminals::TerminalRead> {
        Some(forge::session::terminals::TerminalRead {
            text: if from == 0 {
                "Compiling-forge\n".into()
            } else {
                String::new()
            },
            next: 16,
            lost: false,
            running: true,
            exit: None,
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

    let mut tty = Tty::forge(home.path(), &[], &["tui"]);
    tty.wait_for("build").await;
    tty.send(b"\r");
    tty.wait_for("Compiling").await;
    tty.wait_for("pty").await;

    tty.send(b"q");
    tty.send(b"q");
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
    fn read(&self, _: u32, _: u64) -> Option<forge::session::terminals::TerminalRead> {
        Some(forge::session::terminals::TerminalRead {
            text: String::new(),
            next: 0,
            lost: false,
            running: true,
            exit: None,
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

    let mut tty = Tty::forge(home.path(), &[], &["tui"]);
    tty.wait_for("build").await;
    tty.send(b"\r");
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

    // Esc stops typing (apart from the next key, or it reads as Alt+key), then
    // `q` goes back and a second `q` leaves.
    tty.send(b"\x1b");
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.send(b"q");
    tty.send(b"q");
    assert_eq!(tty.exit_code().await, 0);
}
