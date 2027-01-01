//! Listing sessions from their files (ARCHITECTURE.md section 12.1).

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::time::{Duration, SystemTime};

use forge::agent::events::{EventPayload, StopReason};
use forge::session::EventLog;
use forge::session::list::list;
use forge::session::state::SessionState;
use forge::session::store::JsonlSession;
use serde_json::json;

fn start(cwd: &str, input: &str) -> EventPayload {
    EventPayload::RunStart {
        input: input.into(),
        cwd: cwd.into(),
        provider: "fake".into(),
        model: "fake-1".into(),
        context_window: None,
        mode: None,
        effort: None,
    }
}

fn end() -> EventPayload {
    EventPayload::RunEnd {
        reason: StopReason::FinalResponse,
    }
}

/// A session with these events, closed again as if its process had exited.
fn session(dir: &Path, id: &str, events: Vec<EventPayload>) {
    let mut s = JsonlSession::create(dir, id).unwrap();
    for payload in events {
        s.append(0, payload).unwrap();
    }
}

/// Pin the log's modification time, which is what orders the listing.
fn modified(dir: &Path, id: &str, seconds_ago: u64) {
    let file = OpenOptions::new()
        .append(true)
        .open(dir.join(format!("{id}.jsonl")))
        .unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(seconds_ago))
        .unwrap();
}

#[test]
fn no_directory_means_no_sessions() {
    let dir = tempfile::tempdir().unwrap();
    assert!(list(&dir.path().join("never-created")).unwrap().is_empty());
}

#[test]
fn each_session_shows_its_state_where_it_started_and_what_it_was_asked() {
    let dir = tempfile::tempdir().unwrap();
    session(dir.path(), "done", vec![start("/a", "build x"), end()]);
    session(dir.path(), "crashed", vec![start("/b", "fix y")]);

    let listed = list(dir.path()).unwrap();
    let get = |id: &str| {
        listed
            .iter()
            .find(|l| l.id == id)
            .unwrap()
            .summary
            .as_ref()
            .unwrap()
    };
    assert_eq!(get("done").state, SessionState::Completed);
    assert_eq!(get("done").cwd.as_deref(), Some("/a"));
    assert_eq!(get("done").prompt.as_deref(), Some("build x"));
    assert_eq!(get("crashed").state, SessionState::Interrupted);
}

#[test]
fn a_live_session_is_running_and_one_awaiting_approval_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut live = JsonlSession::create(dir.path(), "live").unwrap();
    live.append(0, start("/a", "go")).unwrap();
    let mut asking = JsonlSession::create(dir.path(), "asking").unwrap();
    asking.append(0, start("/a", "go")).unwrap();
    asking
        .append(
            1,
            EventPayload::ApprovalRequired {
                id: "c1".into(),
                tool: "bash".into(),
                args: json!({}),
                reason: "runs a command".into(),
                can_remember: false,
                covers: None,
            },
        )
        .unwrap();

    let listed = list(dir.path()).unwrap();
    let state = |id: &str| {
        listed
            .iter()
            .find(|l| l.id == id)
            .unwrap()
            .summary
            .as_ref()
            .unwrap()
            .state
    };
    assert_eq!(state("live"), SessionState::Running);
    assert_eq!(state("asking"), SessionState::WaitingApproval);
}

#[test]
fn a_resumed_session_shows_its_latest_run() {
    let dir = tempfile::tempdir().unwrap();
    let events = vec![start("/a", "first"), end(), start("/a", "second")];
    session(dir.path(), "s", events);
    let listed = list(dir.path()).unwrap();
    let summary = listed[0].summary.as_ref().unwrap();
    assert_eq!(summary.prompt.as_deref(), Some("second"));
    assert_eq!(summary.state, SessionState::Interrupted);
}

#[test]
fn newest_first() {
    let dir = tempfile::tempdir().unwrap();
    for id in ["old", "new", "middle"] {
        session(dir.path(), id, vec![start("/a", "x"), end()]);
    }
    modified(dir.path(), "old", 3000);
    modified(dir.path(), "middle", 200);
    modified(dir.path(), "new", 5);
    let ids: Vec<_> = list(dir.path())
        .unwrap()
        .into_iter()
        .map(|l| l.id)
        .collect();
    assert_eq!(ids, ["new", "middle", "old"]);
}

#[test]
fn lock_files_and_artifact_folders_are_not_sessions() {
    let dir = tempfile::tempdir().unwrap();
    session(dir.path(), "s1", vec![start("/a", "x"), end()]);
    fs::create_dir_all(dir.path().join("s1/artifacts")).unwrap();
    fs::write(dir.path().join("notes.txt"), "hi").unwrap();
    let ids: Vec<_> = list(dir.path())
        .unwrap()
        .into_iter()
        .map(|l| l.id)
        .collect();
    assert_eq!(ids, ["s1"]);
}

#[test]
fn one_corrupt_log_does_not_hide_the_others() {
    let dir = tempfile::tempdir().unwrap();
    session(dir.path(), "good", vec![start("/a", "x"), end()]);
    fs::write(dir.path().join("bad.jsonl"), "not json\n{\"seq\":1}\n").unwrap();
    let listed = list(dir.path()).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(
        listed
            .iter()
            .find(|l| l.id == "bad")
            .unwrap()
            .summary
            .is_err()
    );
    assert!(
        listed
            .iter()
            .find(|l| l.id == "good")
            .unwrap()
            .summary
            .is_ok()
    );
}

#[test]
fn the_summary_carries_the_model_the_window_and_the_last_measured_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let usage = |n| EventPayload::Usage {
        input_tokens: n,
        output_tokens: 10,
        cache_read_tokens: None,
        cost_usd: None,
        summary: false,
    };
    let mut windowed = start("/w", "go");
    if let EventPayload::RunStart { context_window, .. } = &mut windowed {
        *context_window = Some(100_000);
    }
    session(
        dir.path(),
        "a",
        vec![windowed, usage(30_000), usage(41_200)],
    );
    let summary = list(dir.path()).unwrap().remove(0).summary.unwrap();
    assert_eq!(summary.model.as_deref(), Some("fake-1"));
    assert_eq!(summary.context_window, Some(100_000));
    assert_eq!(
        summary.context_tokens,
        Some(41_200),
        "the newest, not the first"
    );
    assert_eq!(summary.recent.len(), 3);

    // After a prune the old measurement describes a prompt that is gone, so
    // the gauge must show nothing rather than a stale figure.
    session(
        dir.path(),
        "b",
        vec![
            start("/w", "go"),
            usage(90_000),
            EventPayload::ContextPruned {
                ids: vec!["c1".into()],
            },
        ],
    );
    let b = list(dir.path())
        .unwrap()
        .into_iter()
        .find(|l| l.id == "b")
        .unwrap();
    assert_eq!(b.summary.unwrap().context_tokens, None);
}

#[test]
fn a_log_written_before_the_window_was_recorded_still_reads() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("old.jsonl"),
        r#"{"seq":0,"ts":"2026-01-01T00:00:00Z","turn":0,"type":"run.start","input":"x","cwd":"/w","provider":"p","model":"m"}
"#,
    )
    .unwrap();
    let summary = list(dir.path()).unwrap().remove(0).summary.unwrap();
    assert_eq!(summary.context_window, None);
    assert_eq!(summary.model.as_deref(), Some("m"));
}
