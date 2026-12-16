//! The per-session control socket (ARCHITECTURE.md section 12.1): how a
//! detached session is approved and cancelled.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::Path;
use std::time::Duration;

use forge::agent::events::ApprovalChoice;
use forge::security::permissions::{ApprovalRequest, Approver};
use forge::session::control::{Request, send, serve, socket_path};
use forge::session::ipc;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

fn asked(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        id: id.into(),
        tool: "bash".into(),
        args: json!({"command": "make"}),
        reason: "runs a command".into(),
    }
}

fn approve(id: &str, allow: bool) -> Request {
    Request::Approve {
        id: id.into(),
        allow,
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .expect("timed out")
}

#[tokio::test]
async fn an_answer_reaches_a_waiting_approval() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();

    let waiting = tokio::spawn(async move { approver.ask(asked("c1")).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    send(dir.path(), "s1", &approve("c1", true)).await.unwrap();

    assert_eq!(within(waiting).await.unwrap(), ApprovalChoice::Allow);
}

#[tokio::test]
async fn a_denial_is_a_denial() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    let waiting = tokio::spawn(async move { approver.ask(asked("c1")).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    send(dir.path(), "s1", &approve("c1", false)).await.unwrap();
    assert_eq!(within(waiting).await.unwrap(), ApprovalChoice::Deny);
}

#[tokio::test]
async fn an_answer_that_arrives_first_is_not_lost() {
    // The runtime logs the question before it starts waiting, so a client
    // following the log can answer before anyone is listening.
    let dir = tempfile::tempdir().unwrap();
    let (_server, approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();

    send(dir.path(), "s1", &approve("c1", true)).await.unwrap();
    // Let the server task process the line.
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert_eq!(
        within(approver.ask(asked("c1"))).await,
        ApprovalChoice::Allow
    );
}

#[tokio::test]
async fn an_answer_only_applies_to_its_own_call() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    send(dir.path(), "s1", &approve("other", true))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let waiting = tokio::spawn(async move { approver.ask(asked("c1")).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !waiting.is_finished(),
        "an answer for another call must not release this one"
    );
    waiting.abort();
}

#[tokio::test]
async fn cancel_trips_the_session_token() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let (_server, _approver) = serve(dir.path(), "s1", cancel.clone()).unwrap();
    send(dir.path(), "s1", &Request::Cancel).await.unwrap();
    within(cancel.cancelled()).await;
}

#[tokio::test]
async fn nonsense_does_not_kill_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let (_server, approver) = serve(dir.path(), "s1", cancel.clone()).unwrap();

    for junk in [
        &b"not json\n"[..],
        b"{\"op\":\"launch_missiles\"}\n",
        b"\xff\xfe\n",
        b"{\"op\":",
    ] {
        let mut stream = ipc::connect(&socket_path(dir.path(), "s1")).await.unwrap();
        stream.write_all(junk).await.unwrap();
    }
    assert!(!cancel.is_cancelled(), "junk must not cancel the session");

    send(dir.path(), "s1", &approve("c1", true)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        within(approver.ask(asked("c1"))).await,
        ApprovalChoice::Allow,
        "the server still works after bad input"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn the_socket_is_private_and_goes_away_with_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_path(dir.path(), "s1");
    {
        let (_server, _approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "a socket anyone can write to is a remote control for anyone"
        );
    }
    assert!(
        !Path::new(&path).exists(),
        "a stale socket would look like a live session"
    );
}

// A crash leaves a socket file behind on Unix. A pipe has no file to leave.
#[cfg(unix)]
#[tokio::test]
async fn a_leftover_socket_from_a_crash_does_not_block_a_new_session() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(socket_path(dir.path(), "s1"), "left by a crash").unwrap();
    assert!(serve(dir.path(), "s1", CancellationToken::new()).is_ok());
}

#[tokio::test]
async fn sending_to_a_session_that_is_not_running_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let error = send(dir.path(), "never-started", &Request::Cancel)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not running"), "{error}");
}

// A socket file with nobody behind it is the same answer, not a hang.
#[cfg(unix)]
#[tokio::test]
async fn a_dead_sockets_file_is_not_a_running_session() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(socket_path(dir.path(), "dead"), "").unwrap();
    let error = send(dir.path(), "dead", &Request::Cancel)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not running"), "{error}");
}

// A pipe lives and dies with its server: nothing to find after it is dropped.
#[tokio::test]
async fn a_dropped_server_is_not_a_running_session() {
    let dir = tempfile::tempdir().unwrap();
    drop(serve(dir.path(), "s1", CancellationToken::new()).unwrap());
    let error = send(dir.path(), "s1", &Request::Cancel).await.unwrap_err();
    assert!(error.to_string().contains("not running"), "{error}");
}

// --- terminals: the first requests that get an answer ---------------------------

use forge::session::control::{Reply, ask};
use forge::session::terminals::{TerminalInfo, TerminalRead, Terminals};
use std::sync::Arc;

struct One;

impl Terminals for One {
    fn list(&self) -> Vec<TerminalInfo> {
        vec![TerminalInfo {
            id: 1,
            command: "make".into(),
            running: true,
        }]
    }
    fn read(&self, id: u32, from: u64) -> Option<TerminalRead> {
        (id == 1).then(|| TerminalRead {
            text: format!("from {from}"),
            next: from + 7,
            lost: false,
            running: true,
            exit: None,
        })
    }
}

#[tokio::test]
async fn a_viewer_gets_an_answer_about_the_terminals() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    server.offer_terminals(Arc::new(One));

    let reply = within(ask(dir.path(), "s1", &Request::Terminals))
        .await
        .unwrap();
    let Reply::Terminals { list } = reply else {
        panic!("wrong reply")
    };
    assert_eq!(list[0].command, "make");

    let read = within(ask(
        dir.path(),
        "s1",
        &Request::ReadTerminal { id: 1, from: 40 },
    ))
    .await
    .unwrap();
    assert_eq!(
        read,
        Reply::Read {
            read: Some(TerminalRead {
                text: "from 40".into(),
                next: 47,
                lost: false,
                running: true,
                exit: None
            })
        }
    );
    let missing = within(ask(
        dir.path(),
        "s1",
        &Request::ReadTerminal { id: 9, from: 0 },
    ))
    .await
    .unwrap();
    assert_eq!(missing, Reply::Read { read: None });
}

#[tokio::test]
async fn a_session_with_no_terminals_to_offer_answers_with_none() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, _approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    let reply = within(ask(dir.path(), "s1", &Request::Terminals))
        .await
        .unwrap();
    assert_eq!(reply, Reply::Terminals { list: vec![] });
}

#[tokio::test]
async fn asking_a_session_that_is_not_running_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let error = ask(dir.path(), "gone", &Request::Terminals)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not running"), "{error}");
}

// --- a person typing --------------------------------------------------------------

use std::sync::Mutex;

/// Remembers what was typed. Terminal 2 does not exist.
#[derive(Default)]
struct Records(Mutex<Vec<(u32, String)>>);

impl Terminals for Records {
    fn list(&self) -> Vec<TerminalInfo> {
        vec![]
    }
    fn read(&self, _: u32, _: u64) -> Option<TerminalRead> {
        None
    }
    fn write(&self, id: u32, text: &str) -> Result<(), String> {
        if id == 2 {
            return Err("no terminal 2".into());
        }
        self.0.lock().unwrap().push((id, text.to_owned()));
        Ok(())
    }
}

fn type_to(id: u32, text: &str) -> Request {
    Request::Type {
        id,
        text: text.into(),
    }
}

#[tokio::test]
async fn typing_is_done_before_the_answer_so_lines_stay_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    let records = Arc::new(Records::default());
    server.offer_terminals(records.clone());

    for line in ["first\n", "second\n"] {
        let reply = within(ask(dir.path(), "s1", &type_to(1, line)))
            .await
            .unwrap();
        assert_eq!(reply, Reply::Typed { error: None });
        // The answer came back, so the write has already happened.
        assert_eq!(records.0.lock().unwrap().last().unwrap().1, line);
    }
    assert_eq!(records.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_refused_write_comes_back_as_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    server.offer_terminals(Arc::new(Records::default()));
    let reply = within(ask(dir.path(), "s1", &type_to(2, "x")))
        .await
        .unwrap();
    assert_eq!(
        reply,
        Reply::Typed {
            error: Some("no terminal 2".into())
        }
    );
}

#[tokio::test]
async fn a_session_that_can_only_be_watched_says_it_cannot_be_typed_to() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    // `One` implements only the read side.
    server.offer_terminals(Arc::new(One));
    let Reply::Typed { error } = within(ask(dir.path(), "s1", &type_to(1, "x")))
        .await
        .unwrap()
    else {
        panic!("wrong reply")
    };
    assert!(error.unwrap().contains("cannot be typed to"));
}

#[tokio::test]
async fn a_session_with_no_terminals_at_all_refuses_too() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, _approver) = serve(dir.path(), "s1", CancellationToken::new()).unwrap();
    let Reply::Typed { error } = within(ask(dir.path(), "s1", &type_to(1, "x")))
        .await
        .unwrap()
    else {
        panic!("wrong reply")
    };
    assert_eq!(error.as_deref(), Some("this session has no terminals"));
}
