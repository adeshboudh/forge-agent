//! A session's name: derived from its log (a rename, else the first message),
//! changed only by appending `session.rename`.

use std::fs;
use std::path::Path;

use forge::agent::context::build_messages;
use forge::agent::events::{EventPayload, StopReason};
use forge::session::EventLog;
use forge::session::list::list;
use forge::session::name::{self, Name, check_name, title_from};
use forge::session::state::summarize;
use forge::session::store::{JsonlSession, log_path, read_events};

fn start(input: &str) -> EventPayload {
    EventPayload::RunStart {
        input: input.into(),
        cwd: "/work".into(),
        provider: "fake".into(),
        model: "fake-1".into(),
        context_window: None,
        mode: None,
        effort: None,
    }
}

fn end() -> EventPayload {
    EventPayload::RunEnd { reason: StopReason::FinalResponse }
}

fn session(dir: &Path, id: &str, events: Vec<EventPayload>) {
    let mut s = JsonlSession::create(dir, id).unwrap();
    for payload in events {
        s.append(1, payload).unwrap();
    }
}

fn name_of(dir: &Path, id: &str) -> Option<String> {
    summarize(dir, id).unwrap().name
}

#[test]
fn the_automatic_name_is_the_first_line_of_the_first_message_cut_short() {
    assert_eq!(title_from("fix the login redirect").unwrap(), "fix the login redirect");
    assert_eq!(title_from("\n\n  a   b\tc  \nsecond line").unwrap(), "a b c");
    assert_eq!(title_from("x\u{1b}[2Jy").unwrap(), "x[2Jy", "control characters are dropped");
    assert_eq!(title_from("   \n\t "), None);
    let long = "word ".repeat(40);
    let t = title_from(&long).unwrap();
    assert!(t.chars().count() <= 60 && t.ends_with('…'), "{t:?}");
}

#[test]
fn a_session_is_called_what_its_first_message_said_and_later_runs_do_not_rename_it() {
    let dir = tempfile::tempdir().unwrap();
    session(
        dir.path(),
        "a",
        vec![start("add a --version flag"), end(), start("now document it"), end()],
    );
    assert_eq!(name_of(dir.path(), "a").as_deref(), Some("add a --version flag"));
    // The latest run's prompt is still there, for the table that wants it.
    assert_eq!(summarize(dir.path(), "a").unwrap().prompt.as_deref(), Some("now document it"));
}

#[test]
fn a_rename_wins_and_the_latest_rename_wins() {
    let dir = tempfile::tempdir().unwrap();
    session(
        dir.path(),
        "a",
        vec![
            start("first"),
            EventPayload::SessionRename { name: "one".into() },
            end(),
            start("second run"),
            EventPayload::SessionRename { name: "two".into() },
        ],
    );
    assert_eq!(name_of(dir.path(), "a").as_deref(), Some("two"));
    let mut n = Name::default();
    n.see(&start("hello"));
    assert!(!n.is_custom() && n.get() == Some("hello"));
    n.see(&EventPayload::SessionRename { name: "mine".into() });
    assert!(n.is_custom() && n.get() == Some("mine"));
}

#[test]
fn a_session_with_no_run_has_no_name() {
    let dir = tempfile::tempdir().unwrap();
    session(dir.path(), "a", vec![]);
    assert_eq!(name_of(dir.path(), "a"), None);
}

#[test]
fn a_name_is_checked_before_it_is_written() {
    assert_eq!(check_name("  my task  ").unwrap(), "my task");
    for bad in ["", "   ", "two\nlines", "tab\there", "esc\u{1b}[2J"] {
        assert!(check_name(bad).is_err(), "{bad:?}");
    }
    assert!(check_name(&"a".repeat(80)).is_ok());
    assert!(check_name(&"a".repeat(81)).is_err());
}

#[test]
fn rename_appends_one_event_and_keeps_the_log_in_order() {
    let dir = tempfile::tempdir().unwrap();
    session(dir.path(), "a", vec![start("first"), end()]);
    let done = name::rename(dir.path(), "a", "  Login redirect  ").unwrap();
    assert_eq!(done, "Login redirect");
    let events = read_events(&log_path(dir.path(), "a")).unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[2].seq, 2, "the next seq, no gap");
    assert!(matches!(&events[2].payload, EventPayload::SessionRename { name } if name == "Login redirect"));
    let last = fs::read_to_string(log_path(dir.path(), "a")).unwrap();
    assert!(last.lines().last().unwrap().contains(r#""type":"session.rename""#), "{last}");
    assert_eq!(name_of(dir.path(), "a").as_deref(), Some("Login redirect"));
}

#[test]
fn a_running_session_is_not_renamed_and_its_log_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    session(dir.path(), "a", vec![start("first")]);
    let before = fs::read(log_path(dir.path(), "a")).unwrap();
    // A worker holds the log: the lock is taken for as long as this lives.
    let _worker = JsonlSession::open(dir.path(), "a").unwrap();
    let error = name::rename(dir.path(), "a", "x").unwrap_err().to_string();
    assert!(error.contains("is running") && error.contains("one writer"), "{error}");
    assert_eq!(fs::read(log_path(dir.path(), "a")).unwrap(), before);
}

#[test]
fn an_id_that_is_a_path_or_does_not_exist_is_refused_and_nothing_is_created() {
    let dir = tempfile::tempdir().unwrap();
    for bad in ["../x", "a/b", "", ".."] {
        assert!(name::rename(dir.path(), bad, "x").is_err(), "{bad:?}");
    }
    let error = name::rename(dir.path(), "nope", "x").unwrap_err().to_string();
    assert!(error.contains("no session"), "{error}");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "no stray log or lock file");
}

#[test]
fn the_model_never_sees_a_rename() {
    let dir = tempfile::tempdir().unwrap();
    session(
        dir.path(),
        "a",
        vec![
            start("hello"),
            EventPayload::UserMessage { text: "hello".into() },
            EventPayload::AssistantMessage { text: "hi".into(), is_final: true },
            end(),
        ],
    );
    let plain = build_messages(&read_events(&log_path(dir.path(), "a")).unwrap());
    name::rename(dir.path(), "a", "secret title").unwrap();
    let events = read_events(&log_path(dir.path(), "a")).unwrap();
    let with = build_messages(&events);
    assert_eq!(format!("{plain:?}"), format!("{with:?}"));
    assert!(!format!("{with:?}").contains("secret title"));
}

#[test]
fn the_listing_carries_the_name() {
    let dir = tempfile::tempdir().unwrap();
    session(dir.path(), "a", vec![start("first message"), end()]);
    name::rename(dir.path(), "b-missing", "x").unwrap_err();
    session(dir.path(), "b", vec![start("other"), end()]);
    name::rename(dir.path(), "b", "Renamed").unwrap();
    let listed = list(dir.path()).unwrap();
    let names: Vec<(String, Option<String>)> = listed
        .into_iter()
        .map(|l| (l.id, l.summary.unwrap().name))
        .collect();
    assert!(names.contains(&("a".into(), Some("first message".into()))), "{names:?}");
    assert!(names.contains(&("b".into(), Some("Renamed".into()))), "{names:?}");
}
