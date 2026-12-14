//! Reading a log while another process writes it, for `forge attach`.
//!
//! Only new bytes are read each time, and a line counts only once its newline
//! is there: the same commit rule the writer and the loader use, so a viewer
//! never shows half an event.
//!
//! The follower remembers where the last *complete* line ended and nothing
//! past it. A half-written line is read again next time, which is a few bytes
//! of rework and makes it immune to the writer cutting that line off, as
//! `JsonlSession::open` does when it resumes a crashed session. Remembering the
//! fragment instead breaks: the file can grow past the old offset, and the
//! fragment then glues onto the wrong bytes into a line that still parses.
//!
//! NAIVE: callers poll. The spec has file notifications (inotify); polling
//! every 100 ms is simple, portable and invisible next to a model call.

use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::PathBuf;

use super::SessionError;
use super::store::parse;
use crate::agent::events::Event;

pub struct Follower {
    path: PathBuf,
    /// Bytes up to the end of the last complete line already returned.
    committed: u64,
}

impl Follower {
    pub fn new(path: PathBuf) -> Self {
        Self { path, committed: 0 }
    }

    /// Events committed since the last call. A log that does not exist yet has
    /// none: the session may be about to start.
    pub fn poll(&mut self) -> Result<Vec<Event>, SessionError> {
        let fail = |e: std::io::Error| SessionError(format!("{}: {e}", self.path.display()));
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(fail(e)),
        };
        file.seek(SeekFrom::Start(self.committed)).map_err(fail)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(fail)?;

        let (events, consumed) = parse(&self.path, &bytes)?;
        self.committed += consumed as u64;
        Ok(events)
    }
}
