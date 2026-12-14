//! Following a log that another process is writing (ARCHITECTURE.md section
//! 12.1): `forge attach` reads only what is new.

use std::fs;
use std::path::PathBuf;

use forge::agent::events::EventPayload;
use forge::session::EventLog;
use forge::session::follow::Follower;
use forge::session::store::JsonlSession;

fn say(text: &str) -> EventPayload {
    EventPayload::UserMessage { text: text.into() }
}

fn texts(events: &[forge::agent::events::Event]) -> Vec<String> {
    events
        .iter()
        .map(|e| match &e.payload {
            EventPayload::UserMessage { text } => text.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

fn path(dir: &tempfile::TempDir, id: &str) -> PathBuf {
    dir.path().join(format!("{id}.jsonl"))
}

#[test]
fn a_log_that_does_not_exist_yet_is_empty_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut follower = Follower::new(path(&dir, "later"));
    assert!(follower.poll().unwrap().is_empty());
}

#[test]
fn each_poll_returns_only_what_is_new() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = JsonlSession::create(dir.path(), "s1").unwrap();
    let mut follower = Follower::new(path(&dir, "s1"));

    session.append(0, say("one")).unwrap();
    session.append(0, say("two")).unwrap();
    assert_eq!(texts(&follower.poll().unwrap()), ["one", "two"]);
    assert!(follower.poll().unwrap().is_empty(), "nothing new");

    session.append(0, say("three")).unwrap();
    assert_eq!(texts(&follower.poll().unwrap()), ["three"]);
}

#[test]
fn it_starts_with_what_was_already_there() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = JsonlSession::create(dir.path(), "s1").unwrap();
    session.append(0, say("old")).unwrap();
    let mut follower = Follower::new(path(&dir, "s1"));
    assert_eq!(texts(&follower.poll().unwrap()), ["old"]);
}

#[test]
fn a_line_still_being_written_is_not_returned_until_it_is_finished() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut session = JsonlSession::create(dir.path(), "s1").unwrap();
        session.append(0, say("first")).unwrap();
        session.append(0, say("second")).unwrap();
    }
    let whole = fs::read(path(&dir, "s1")).unwrap();
    // Cut the second line in the middle: a writer caught mid-write.
    fs::write(path(&dir, "s1"), &whole[..whole.len() - 12]).unwrap();

    let mut follower = Follower::new(path(&dir, "s1"));
    assert_eq!(texts(&follower.poll().unwrap()), ["first"]);
    assert!(
        follower.poll().unwrap().is_empty(),
        "half a line is not an event"
    );

    // The writer finishes the line.
    fs::write(path(&dir, "s1"), &whole).unwrap();
    assert_eq!(texts(&follower.poll().unwrap()), ["second"]);
}

#[test]
fn a_finished_line_that_is_not_an_event_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(path(&dir, "bad"), "this is not json\n").unwrap();
    let mut follower = Follower::new(path(&dir, "bad"));
    assert!(follower.poll().is_err());
}

#[test]
fn a_viewer_survives_the_writer_cutting_a_torn_line_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut session = JsonlSession::create(dir.path(), "s1").unwrap();
        session.append(0, say("first")).unwrap();
        session.append(0, say("second")).unwrap();
    }
    let whole = fs::read(path(&dir, "s1")).unwrap();
    fs::write(path(&dir, "s1"), &whole[..whole.len() - 12]).unwrap();

    // The viewer has read the fragment of "second" and is holding it.
    let mut follower = Follower::new(path(&dir, "s1"));
    assert_eq!(texts(&follower.poll().unwrap()), ["first"]);

    // Resuming cuts the fragment off, then appends. The new line must not share
    // a prefix with the cut one: every event starts `{"seq":N,"ts":...,"turn":0,
    // "type":"user.message"`, so a stale offset can glue the old fragment to the
    // new line's tail and still parse, with the old line's timestamp.
    let mut resumed = JsonlSession::open(dir.path(), "s1").unwrap();
    let reminder = EventPayload::ContextReminder {
        text: "note".into(),
    };
    resumed.append(12, reminder.clone()).unwrap();

    let events = follower.poll().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload, reminder);
    assert_eq!(events[0].turn, 12);
    assert_eq!(
        events[0].seq, 1,
        "the cut line's seq is reused, so none is skipped"
    );
}
