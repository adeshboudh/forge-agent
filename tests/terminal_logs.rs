//! Terminal logs on disk (docs/adr/0002): what is kept, for whom, until when.

use std::fs;
use std::path::Path;

use forge::session::store::JsonlSession;
use forge::session::terminals::purge_dead_logs;

fn log_for(sessions: &Path, id: &str) {
    let logs = sessions.join(id).join("artifacts/terminals/1");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("0001.log"), "from a terminal\n").unwrap();
    // Not a terminal log: saved bash output sits beside them.
    fs::write(
        sessions.join(id).join("artifacts/call-1.log"),
        "bash output\n",
    )
    .unwrap();
}

#[test]
fn a_dead_sessions_terminal_logs_go_and_a_live_ones_stay() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path();
    // `live` holds its lock, as a running session does; `dead` had one and let go.
    let _live = JsonlSession::create(sessions, "live").unwrap();
    drop(JsonlSession::create(sessions, "dead").unwrap());
    // `never` crashed before it ever took a lock.
    for id in ["live", "dead", "never"] {
        log_for(sessions, id);
    }

    purge_dead_logs(sessions);

    assert!(
        sessions
            .join("live/artifacts/terminals/1/0001.log")
            .exists()
    );
    for id in ["dead", "never"] {
        assert!(
            !sessions.join(id).join("artifacts/terminals").exists(),
            "{id}"
        );
        assert!(
            sessions.join(id).join("artifacts/call-1.log").exists(),
            "{id}: only terminal logs are removed, not saved bash output"
        );
    }
}

#[test]
fn a_sessions_folder_that_does_not_exist_is_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    purge_dead_logs(&dir.path().join("nothing-here"));
}
