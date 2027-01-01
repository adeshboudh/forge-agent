use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use forge::agent::events::{Event, EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, says};
use forge::session::state::{SessionState, session_state};
use forge::session::store::{JsonlSession, read_events};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use serde_json::json;
use tempfile::TempDir;

fn text(value: &str) -> EventPayload {
    EventPayload::UserMessage { text: value.into() }
}

fn delta() -> EventPayload {
    EventPayload::AssistantDelta { text: "he".into() }
}

fn approval() -> EventPayload {
    EventPayload::ApprovalRequired {
        id: "t1".into(),
        tool: "bash".into(),
        args: json!({}),
        reason: "writes".into(),
        can_remember: false,
        covers: None,
    }
}

fn started() -> EventPayload {
    EventPayload::RunStart {
        input: "go".into(),
        cwd: "/repo".into(),
        provider: "fake".into(),
        model: "fake-1".into(),
        context_window: None,
        mode: None,
        effort: None,
    }
}

fn ended(reason: StopReason) -> EventPayload {
    EventPayload::RunEnd { reason }
}

fn log_path(dir: &TempDir, id: &str) -> PathBuf {
    dir.path().join(format!("{id}.jsonl"))
}

#[test]
fn round_trips_durable_events() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = JsonlSession::create(dir.path(), "s1").unwrap();
    session.append(0, started()).unwrap();
    session.append(0, text("hi")).unwrap();

    let read = read_events(&log_path(&dir, "s1")).unwrap();
    assert_eq!(read, session.events());
    assert_eq!(read.len(), 2);
}

#[test]
fn deltas_are_not_written_and_leave_no_seq_gap() {
    let dir = tempfile::tempdir().unwrap();
    let mut disk = JsonlSession::create(dir.path(), "s1").unwrap();
    let mut memory = MemoryLog::default();
    for log in [&mut disk as &mut dyn EventLog, &mut memory] {
        log.append(0, text("a")).unwrap();
        log.append(1, delta()).unwrap();
        log.append(1, text("b")).unwrap();
        let seqs: Vec<u64> = log.events().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, [0, 1]);
    }
    assert_eq!(
        fs::read_to_string(log_path(&dir, "s1"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn seq_continues_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    JsonlSession::create(dir.path(), "s1")
        .unwrap()
        .append(0, text("a"))
        .unwrap();

    let mut session = JsonlSession::open(dir.path(), "s1").unwrap();
    assert_eq!(session.append(0, text("b")).unwrap().seq, 1);
}

#[test]
fn torn_tail_is_cut_before_appending() {
    let dir = tempfile::tempdir().unwrap();
    JsonlSession::create(dir.path(), "s1")
        .unwrap()
        .append(0, text("a"))
        .unwrap();
    // A crash half-way through a line.
    fs::OpenOptions::new()
        .append(true)
        .open(log_path(&dir, "s1"))
        .unwrap()
        .write_all(b"{\"seq\":1,\"ts\":\"2026")
        .unwrap();

    // Readers ignore it without touching the file.
    assert_eq!(read_events(&log_path(&dir, "s1")).unwrap().len(), 1);

    let mut session = JsonlSession::open(dir.path(), "s1").unwrap();
    session.append(0, text("b")).unwrap();
    drop(session);

    let read = read_events(&log_path(&dir, "s1")).unwrap();
    let seqs: Vec<u64> = read.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, [0, 1]);
}

#[test]
fn bad_middle_line_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    JsonlSession::create(dir.path(), "s1")
        .unwrap()
        .append(0, text("a"))
        .unwrap();
    let good = fs::read_to_string(log_path(&dir, "s1")).unwrap();
    fs::write(log_path(&dir, "s1"), format!("{good}garbage\n{good}")).unwrap();

    let error = JsonlSession::open(dir.path(), "s1")
        .map(|_| ())
        .unwrap_err();
    assert!(error.to_string().contains("line 2"), "{error}");
}

#[test]
fn second_writer_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let first = JsonlSession::create(dir.path(), "s1").unwrap();
    let error = JsonlSession::open(dir.path(), "s1")
        .map(|_| ())
        .unwrap_err();
    assert!(error.to_string().contains("in use"), "{error}");

    drop(first);
    assert!(JsonlSession::open(dir.path(), "s1").is_ok());
}

#[test]
fn create_never_overwrites_and_open_never_invents() {
    let dir = tempfile::tempdir().unwrap();
    drop(JsonlSession::create(dir.path(), "s1").unwrap());
    assert!(JsonlSession::create(dir.path(), "s1").is_err());
    assert!(JsonlSession::open(dir.path(), "missing").is_err());
}

#[test]
fn session_ids_cannot_leave_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    for id in ["", "../escape", "a/b", "..", ".hidden"] {
        assert!(JsonlSession::create(dir.path(), id).is_err(), "{id:?}");
        assert!(session_state(dir.path(), id).is_err(), "{id:?}");
    }
}

#[cfg(unix)]
#[test]
fn logs_are_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    let _session = JsonlSession::create(&sessions, "s1").unwrap();
    let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(sessions.join("s1.jsonl")), 0o600);
    assert_eq!(mode(sessions), 0o700);
}

/// State while the writer holds the session, then after it is gone.
fn states(events: Vec<EventPayload>) -> (SessionState, SessionState) {
    let dir = tempfile::tempdir().unwrap();
    let mut session = JsonlSession::create(dir.path(), "s1").unwrap();
    for payload in events {
        session.append(0, payload).unwrap();
    }
    let held = session_state(dir.path(), "s1").unwrap();
    drop(session);
    (held, session_state(dir.path(), "s1").unwrap())
}

#[test]
fn a_live_session_is_running_and_a_dead_one_interrupted() {
    assert_eq!(
        states(vec![started()]),
        (SessionState::Running, SessionState::Interrupted)
    );
}

#[test]
fn an_unanswered_approval_is_waiting() {
    assert_eq!(
        states(vec![started(), approval()]),
        (SessionState::WaitingApproval, SessionState::Interrupted)
    );
    let decided = EventPayload::ApprovalDecision {
        id: "t1".into(),
        decision: forge::agent::events::ApprovalChoice::Allow,
        remembered: false,
    };
    assert_eq!(
        states(vec![started(), approval(), decided]).0,
        SessionState::Running
    );
}

#[test]
fn a_finished_run_reports_how_it_ended() {
    for (reason, state) in [
        (StopReason::FinalResponse, SessionState::Completed),
        (StopReason::Cancelled, SessionState::Cancelled),
        (StopReason::Error, SessionState::Failed),
        (StopReason::MaxTurns, SessionState::Failed),
    ] {
        assert_eq!(states(vec![started(), ended(reason)]), (state, state));
    }
}

#[test]
fn only_the_latest_run_counts() {
    let events = vec![started(), ended(StopReason::FinalResponse), started()];
    assert_eq!(states(events).0, SessionState::Running);
}

#[tokio::test]
async fn loop_log_reads_back_equal() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = JsonlSession::create(dir.path(), "s1").unwrap();
    let runtime = Runtime::new(
        Arc::new(FakeProvider::new(vec![says("done")])),
        Arc::new(ToolRegistry::default()),
        RunConfig::new("fake-1", dir.path().into()),
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    runtime
        .run("go", &mut session, tx, Default::default())
        .await
        .unwrap();

    let mut rendered: Vec<Event> = Vec::new();
    while let Some(event) = rx.recv().await {
        rendered.push(event);
    }
    assert_eq!(read_events(&log_path(&dir, "s1")).unwrap(), rendered);
}
