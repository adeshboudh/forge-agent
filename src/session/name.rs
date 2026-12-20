//! A session's name (ARCHITECTURE.md section 12): what a person calls it in
//! `forge ps` and `/sessions`, next to the id that is its file name.
//!
//! The name is *derived*, never stored in a file of its own: the latest
//! `session.rename` event if there is one, otherwise the first message of the
//! first run. That keeps boundary 4 (sessions are events): a rename is one more
//! line in the log, so a replay shows when it happened, and a name cannot drift
//! from the log it names. Claude Code and pi keep a title in the transcript the
//! same way; I have not checked how Codex does it.
//!
//! NAIVE: the automatic name is the first message cut to a line, with no model
//! asked to write a title. A title from a small model reads better ("Fix the
//! login redirect" against "the login page sends me to /home after..."), at the
//! cost of a request per session and a name that is not reproducible.
//!
//! NAIVE: `rename` only writes when no worker holds the log. A running
//! session has exactly one writer (its worker); a second one appending would
//! race it for `seq`. Renaming a running session needs a request on the control
//! socket that the worker turns into the event, the way `SetMode` becomes
//! `mode.change`. That is the next step, not this one.

use std::path::Path;

use super::SessionError;
use super::state::is_held;
use super::store::{JsonlSession, check_id};
use super::EventLog;
use crate::agent::events::EventPayload;

/// The longest name, in characters. The automatic one is cut shorter.
pub const MAX_NAME: usize = 80;
const AUTO_LEN: usize = 60;

/// The first non-empty line of a message, with its whitespace collapsed and
/// control characters dropped, cut to a short line. Not safe to print raw:
/// the places that show it also run it through `one_line`.
pub fn title_from(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let words: Vec<String> = line
        .split_whitespace()
        .map(|w| w.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect();
    let line = words.join(" ");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= AUTO_LEN {
        return Some(line);
    }
    let cut: String = line.chars().take(AUTO_LEN - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// What a person typed as a name, checked: trimmed, one line, not empty, not
/// longer than `MAX_NAME`, no control characters.
pub fn check_name(raw: &str) -> Result<String, SessionError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(SessionError("a name cannot be empty".into()));
    }
    if name.chars().any(char::is_control) {
        return Err(SessionError("a name is one line of plain text".into()));
    }
    if name.chars().count() > MAX_NAME {
        return Err(SessionError(format!("a name is at most {MAX_NAME} characters")));
    }
    Ok(name.to_owned())
}

/// Follows a log event by event, so a viewer that replays one at a time (the
/// TUI) and a reader that has them all (`summarize`) get the same name.
#[derive(Debug, Default, Clone)]
pub struct Name {
    auto: Option<String>,
    custom: Option<String>,
}

impl Name {
    pub fn see(&mut self, payload: &EventPayload) {
        match payload {
            // The first run names the session; later runs do not rename it.
            EventPayload::RunStart { input, .. } if self.auto.is_none() => {
                self.auto = title_from(input);
            }
            EventPayload::SessionRename { name } => self.custom = Some(name.clone()),
            _ => {}
        }
    }

    pub fn get(&self) -> Option<&str> {
        self.custom.as_deref().or(self.auto.as_deref())
    }

    /// True when a person chose it, so it is not the automatic one.
    pub fn is_custom(&self) -> bool {
        self.custom.is_some()
    }
}

/// Give a finished session a name, by appending `session.rename` to its log.
/// Returns the name as recorded.
pub fn rename(dir: &Path, id: &str, raw: &str) -> Result<String, SessionError> {
    let name = check_name(raw)?;
    check_id(id)?;
    // Before opening, so a running session's lock is not even tried for writing.
    if is_held(dir, id)? {
        return Err(SessionError(format!(
            "{id} is running, and a running session's log has one writer. Rename it when it finishes."
        )));
    }
    let mut log = JsonlSession::open(dir, id)?;
    let turn = log.events().last().map_or(0, |e| e.turn);
    log.append(turn, EventPayload::SessionRename { name: name.clone() })?;
    Ok(name)
}
