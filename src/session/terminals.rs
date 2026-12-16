//! What a viewer can ask a running session about its terminals
//! (docs/notes/pty-pane.md).
//!
//! The terminals belong to the session process, and the viewer is another
//! process, so it asks. The control socket serves these through a trait, so
//! `session` does not depend on the tools that own the terminals.
//!
//! Live only, never in the log: output is a view of something that happened,
//! like a streaming delta, and the model's own tool result is the durable copy.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::state::is_held;

/// Delete the terminal logs of sessions whose process is gone. A session that
/// ends normally removes its own; one that crashed leaves them, and this runs
/// whenever a session starts, so they do not pile up. A session whose lock is
/// held (or cannot be checked) is alive for this purpose and is left alone.
pub fn purge_dead_logs(sessions: &Path) {
    let Ok(entries) = fs::read_dir(sessions) else {
        return;
    };
    for entry in entries.flatten() {
        let logs = entry.path().join("artifacts").join("terminals");
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if logs.is_dir() && matches!(is_held(sessions, &id), Ok(false)) {
            let _ = fs::remove_dir_all(&logs);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub id: u32,
    pub command: String,
    pub running: bool,
}

/// What a terminal looks like now. A snapshot, not a stream: a viewer asks
/// again and replaces what it drew, so one that stops for a while has nothing
/// to catch up on and nothing to get out of step (an earlier version sent
/// bytes by offset and had to tell a viewer it had missed some).
///
/// Only the screen: 24 rows, as the model's own reading sees it. Output that
/// has scrolled off is in the terminal's log, which is for searching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRead {
    pub screen: String,
    pub running: bool,
    pub exit: Option<u32>,
    /// Why nothing is being logged, if that is so: the disk is full, say. A
    /// person watching should know before the model needs the log.
    #[serde(default)]
    pub log_trouble: Option<String>,
}

pub trait Terminals: Send + Sync {
    fn list(&self) -> Vec<TerminalInfo>;
    /// `None` when there is no such terminal.
    fn read(&self, id: u32) -> Option<TerminalRead>;

    /// A person types into a terminal. Blocking, so a caller on an async
    /// runtime must not call it on a runtime thread: a program that is not
    /// reading can hold a write for as long as it likes.
    ///
    /// This does not ask for approval, unlike the model's `pty_write`: the
    /// person is the authority. It shares the model's writer, so each call
    /// lands whole and the two cannot tear each other's lines; whose text
    /// comes first is whoever gets the lock first (docs/notes/pty-pane.md).
    ///
    /// The default is for implementors that can only be watched.
    fn write(&self, _id: u32, _text: &str) -> Result<(), String> {
        Err("this session's terminals cannot be typed to".into())
    }
}
