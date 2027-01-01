//! `forge rename` and the NAME column of `forge ps`, run as the real binary.

use std::path::Path;
use std::process::{Command, Output};

use forge::agent::events::{EventPayload, StopReason};
use forge::session::EventLog;
use forge::session::store::JsonlSession;

fn forge(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_forge"))
        .args(args)
        .env("HOME", home)
        .env_remove("USERPROFILE")
        .current_dir(home)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn session(home: &Path, id: &str, input: &str) {
    let dir = home.join(".forge-agent/sessions");
    let mut log = JsonlSession::create(&dir, id).unwrap();
    log.append(
        1,
        EventPayload::RunStart {
            input: input.into(),
            cwd: "/work".into(),
            provider: "fake".into(),
            model: "fake-1".into(),
            context_window: None,
            mode: None,
            effort: None,
        },
    )
    .unwrap();
    log.append(1, EventPayload::RunEnd { reason: StopReason::FinalResponse }).unwrap();
}

#[test]
fn ps_shows_the_name_and_rename_changes_it_with_several_words() {
    let home = tempfile::tempdir().unwrap();
    session(home.path(), "s1", "add a --version flag");
    let ps = forge(home.path(), &["ps"]);
    let table = text(&ps.stdout);
    assert!(table.lines().next().unwrap().contains("NAME"), "{table}");
    assert!(table.contains("add a --version flag"), "{table}");

    let done = forge(home.path(), &["rename", "s1", "Version", "flag", "take", "two"]);
    assert_eq!(done.status.code(), Some(0), "{}", text(&done.stderr));
    assert!(text(&done.stdout).contains("Version flag take two"), "{}", text(&done.stdout));
    let table = text(&forge(home.path(), &["ps"]).stdout);
    assert!(table.contains("Version flag take two") && !table.contains("add a --version"), "{table}");
}

#[test]
fn rename_refuses_a_missing_session_a_path_and_an_empty_name() {
    let home = tempfile::tempdir().unwrap();
    session(home.path(), "s1", "hello");
    let missing = forge(home.path(), &["rename", "nope", "x"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(text(&missing.stderr).contains("no session"), "{}", text(&missing.stderr));
    let path = forge(home.path(), &["rename", "../s1", "x"]);
    assert_eq!(path.status.code(), Some(1));
    let empty = forge(home.path(), &["rename", "s1", " "]);
    assert_eq!(empty.status.code(), Some(1));
    assert!(text(&empty.stderr).contains("empty"), "{}", text(&empty.stderr));
    let table = text(&forge(home.path(), &["ps"]).stdout);
    assert!(table.contains("hello"), "{table}");
}
