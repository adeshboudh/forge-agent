//! What a viewer can ask a running session about its terminals
//! (docs/notes/pty-pane.md).
//!
//! The terminals belong to the session process, and the viewer is another
//! process, so it asks. The control socket serves these through a trait, so
//! `session` does not depend on the tools that own the terminals.
//!
//! Live only, never in the log: output is a view of something that happened,
//! like a streaming delta, and the model's own tool result is the durable copy.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub id: u32,
    pub command: String,
    pub running: bool,
}

/// Output since an offset. Offsets count bytes the terminal has ever printed,
/// so a viewer asks "from where I stopped" and any number of viewers can read
/// without taking anything from the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRead {
    pub text: String,
    /// Where to ask from next time.
    pub next: u64,
    /// The viewer fell behind and the terminal's history no longer reaches
    /// back to where it asked: some output is missing before `text`.
    pub lost: bool,
    pub running: bool,
    pub exit: Option<u32>,
}

pub trait Terminals: Send + Sync {
    fn list(&self) -> Vec<TerminalInfo>;
    /// `None` when there is no such terminal.
    fn read(&self, id: u32, from: u64) -> Option<TerminalRead>;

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
